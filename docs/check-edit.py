"""Exercise the documented patch on a disposable board. No server, shell or user profile."""

import argparse
import difflib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

DOCS = Path(__file__).resolve().parent
FILES = ("tasks.py", "board.py", "test_board.py")
CHANGED = ("tasks.py", "test_board.py")
TEST_NAME = "test_blank_titles_do_not_use_the_limit"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def snapshot(folder):
    return {f: (folder / f).read_bytes() for f in FILES}


def patch_from_guide():
    text = (DOCS / "edit-lab.md").read_text(encoding="utf-8")
    blocks = re.findall(r"^```diff\n(.*?)\n```$", text, flags=re.MULTILINE | re.DOTALL)
    require(len(blocks) == 1, "Expected a single patch in edit-lab.md")
    headers = [line for line in blocks[0].splitlines() if line.startswith("*** ")]
    require(headers == [
        "*** Begin Patch",
        "*** Update File: @lab/tasks.py",
        "*** Update File: @lab/test_board.py",
        "*** End Patch",
    ], "Lab patch must only update two demo files")
    return blocks[0]


def run_tests(folder, count, expect_failure=False):
    # No command or argument is built from a model response, checkpoint or log.
    result = subprocess.run(
        [sys.executable, "-I", "-B", "-X", "utf8", "-m", "unittest", "discover",
         "-s", str(folder), "-p", "test_board.py", "-v"],
        cwd=folder, capture_output=True, encoding="utf-8", timeout=15,
    )
    log = result.stdout + result.stderr
    require(f"Ran {count} tests" in log, log)
    if expect_failure:
        require(result.returncode == 1 and f"FAIL: {TEST_NAME} " in log
                and "FAILED (failures=1)" in log, log)
    else:
        require(result.returncode == 0 and log.rstrip().endswith("OK"), log)
    return result.returncode, log


def exercise(binary, temp):
    workspace = temp / "lab"
    workspace.mkdir()
    for name in FILES:
        shutil.copyfile(DOCS / "demo" / name, workspace / name)
    profile = temp / "lab.json"
    profile.write_text(json.dumps({
        "workspaces": {"lab": str(workspace)}, "default_workspace": "lab",
        "mode": "developer", "tunnel_mode": "none", "recipes": {},
        "allow_shell": False, "allow_screen_capture": False, "kompas_live": False,
    }), encoding="utf-8")
    payload = temp / "args.json"

    def call(tool, expect_conflict=False, **args):
        payload.write_text(json.dumps(args), encoding="utf-8")
        result = subprocess.run(
            [binary, "--config", profile, "--call", tool, "--args-file", payload],
            cwd=temp, capture_output=True, encoding="utf-8", timeout=15,
        )
        if expect_conflict:
            require(result.returncode != 0 and "stale preview; nothing written" in result.stderr,
                    "Expected the old preview to be refused: " + result.stderr)
            return
        require(result.returncode == 0, f"{tool}: {result.stderr}")
        return json.loads(result.stdout)

    status = call("get_status")
    require(status["workspaces"] == ["lab"] and status["mode"] == "developer"
            and not status["allow_shell"], "Wrong temporary profile")
    run_tests(workspace, 4)
    patch = patch_from_guide()

    def preview():
        original = snapshot(workspace)
        result = call("apply_patch", patch=patch, dry_run=True)
        require(original == snapshot(workspace), "Preview changed a source")
        require(result["dry_run"] is True and result["preview_version"], "No preview")
        require(sorted(c["path"] for c in result["changes"]) ==
                sorted("@lab/" + f for f in CHANGED), "Unexpected patch scope")
        return result["preview_version"]

    old_version = preview()
    print("PASS  4 baseline tests; preview left all three files unchanged.")
    comment = b"\n# Parallel author's note: keep this line.\n"
    with (workspace / "tasks.py").open("ab") as file:
        file.write(comment)
    before = snapshot(workspace)
    call("apply_patch", expect_conflict=True, patch=patch, dry_run=False,
         expected_preview=old_version)
    require(before == snapshot(workspace), "A stale preview wrote to the workspace")
    print("PASS  Stale preview refused; neither file was changed.")

    version = preview()
    require(version != old_version, "Preview did not notice the concurrent edit")
    result = call("apply_patch", patch=patch, dry_run=False, expected_preview=version)
    change_id = result["change_id"]
    after = snapshot(workspace)
    require(after["tasks.py"].endswith(comment), "Lost the concurrent change")
    require([f for f in FILES if before[f] != after[f]] == list(CHANGED), "Wrong edit scope")

    # Run the identical new tests on the previous implementation in a separate folder.
    red = temp / "original-with-regression"
    red.mkdir()
    for f in FILES:
        (red / f).write_bytes(after[f] if f == "test_board.py" else before[f])
    run_tests(red, 5, expect_failure=True)
    print("PASS  New test failed alone on the original code.")

    target = {"project": "@lab", "item": "board-title"}
    saved = call("save_checkpoint", **target, files=FILES, expected_revision=0,
                 goal="Skip blank titles before taking a slice", next_step="Verify the limit")
    exit_code, log = run_tests(workspace, 5)
    (workspace / "tests.log").write_text(log, encoding="utf-8")
    diff = "".join(
        line for f in CHANGED for line in difflib.unified_diff(
            before[f].decode("utf-8").splitlines(True), after[f].decode("utf-8").splitlines(True),
            fromfile="a/" + f, tofile="b/" + f,
        )
    )
    (workspace / "board.diff").write_text(diff, encoding="utf-8", newline="")
    call("record_check", **target, revision=saved["revision"], kind="test",
         command_label="Python unittest: board", exit_code=exit_code,
         log="tests.log", diff="board.diff")
    current = call("resume_work", **target)["items"][0]
    require(current["status"] == "recorded_pass" and not current["issues"],
            "The recorded result must refer to the current files")
    print("PASS  All 5 tests passed; the matching checkpoint reports recorded_pass.")

    call("undo_change", change_id=change_id)
    require(snapshot(workspace) == before, "Undo did not restore the exact pre-edit bytes")
    stale = call("resume_work", **target, compact=True)["items"][0]
    require(stale["status"] == "stale" and
            {i["path"] for i in stale["issues"]} == {"@lab/" + f for f in CHANGED},
            "Undo must invalidate the previous test result")
    print("PASS  Undo kept the parallel edit; both changed sources are now stale.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bridge", type=Path, help="Path to a trusted local Rust build")
    binary = parser.parse_args().bridge.resolve(strict=True)
    require(binary.is_file(), "Expected an executable, not a directory")
    with tempfile.TemporaryDirectory(prefix="bridge-lab-") as dirname:
        exercise(binary, Path(dirname).resolve())


if __name__ == "__main__":
    main()

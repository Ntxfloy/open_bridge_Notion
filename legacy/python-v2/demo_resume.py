"""Run: python demo_resume.py. Uses only the standard library and disposable files."""
import difflib
import json
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True

import config_manager
from nb import __version__, checkpoints, references, runtime


def demo():
    fresh_reader = """
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import config_manager
from nb import checkpoints, runtime
config_manager.STATE_DIR = Path(sys.argv[3])
runtime.config = {'workspaces': {'demo': sys.argv[2]}, 'default_workspace': 'demo', 'mode': 'safe'}
print(json.dumps(checkpoints.resume('.', 'meter', 1, 0)['items'][0]))
"""
    print(f"Open Notion Bridge {__version__}: local demo (no server or tunnel)")
    with tempfile.TemporaryDirectory(prefix="bridge-demo-") as tmp:
        directory = Path(tmp)
        project, state = directory / "project", directory / "bridge-state"
        project.mkdir()
        old_config, old_state = runtime.config, config_manager.STATE_DIR
        try:
            runtime.config = {"workspaces": {"demo": str(project)}, "default_workspace": "demo", "mode": "developer"}
            config_manager.STATE_DIR = state
            model = project / "meter.py"
            original = "class Meter:\n    def value(self): return 0\n\nclass Other:\n    def value(self): return 9\n"
            edited = original.replace("return 0", "return 1")
            model.write_text(edited, encoding="utf-8")
            (project / "client.py").write_text(
                "from meter import Meter, Other\n\ndef sample():\n    return Meter().value(), Other().value()\n",
                encoding="utf-8")
            (project / "test_meter.py").write_text(
                "import unittest\nfrom client import sample\n\nclass Reading(unittest.TestCase):\n"
                "    def test_values(self):\n        self.assertEqual(sample(), (1, 9))\n", encoding="utf-8")
            (project / "change.diff").write_text("".join(difflib.unified_diff(
                original.splitlines(True), edited.splitlines(True), "a/meter.py", "b/meter.py")), encoding="utf-8")
            first = checkpoints.save(".", "meter", "Check both readings", "Review the first meter",
                                     ["meter.py", "client.py", "test_meter.py"], 0)
            print("1. Checkpoint:", first["status"])
            command = ["-I", "-B", "-m", "unittest", "discover", "-s", ".", "-v"]
            run = subprocess.run([sys.executable, *command], cwd=project, capture_output=True, timeout=25)
            (project / "test.log").write_bytes(run.stdout + run.stderr)
            if run.returncode:
                raise RuntimeError((run.stdout + run.stderr).decode(errors="replace"))
            checkpoints.checked(".", "meter", first["revision"], "test", "", "", "", False,
                                "python " + " ".join(command), run.returncode, "test.log", "change.diff")

            def fresh():
                result = subprocess.run([sys.executable, "-I", "-B", "-c", fresh_reader,
                                         str(Path(__file__).resolve().parent), str(project), str(state)],
                                        capture_output=True, text=True, check=True, timeout=25)
                return json.loads(result.stdout)

            checked = fresh()
            if checked["status"] != "recorded_pass":
                raise RuntimeError("Fresh session did not see the recorded test.")
            print("2. Fresh Python process:", checked["status"], "| next:", checked["next_step"])
            refs = references.find("meter.py", "Meter.value")["matches"]
            if len(refs) != 1 or refs[0]["path"] != "client.py":
                raise RuntimeError(f"Unexpected reference matches: {refs}")
            print("3. Meter.value:", f'{refs[0]["path"]}:{refs[0]["line"]}:{refs[0]["column"]}',
                  "(Other.value excluded)")
            model.write_text(edited.replace("return 1", "return 2"), encoding="utf-8")
            changed = fresh()
            if changed["status"] != "stale":
                raise RuntimeError("Old evidence must not pass after the input changes.")
            print("4. After source edit:", changed["status"], "|", changed["issues"][0]["path"])
        finally:
            runtime.config, config_manager.STATE_DIR = old_config, old_state
    print("PASS. Temporary project removed.")


if __name__ == "__main__":
    demo()

"""Run after installing requirements.txt. No public socket, tunnel or credentials are needed."""
import json
import os
import re
import shutil
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from starlette.testclient import TestClient
import config_manager
import server
from nb import history, latex, runtime, tools
from nb.bridge_api import install
install()


class ProtocolSmoke(unittest.TestCase):
    def test_initialize_list_preview_apply_read_undo(self):
        with tempfile.TemporaryDirectory(prefix="bridge-sdk-") as tmp:
            directory = Path(tmp)
            project = directory / "project"
            project.mkdir()
            file = project / "notes.txt"
            file.write_bytes(b"before\n")
            cfg = config_manager.default_config()
            cfg.update(workspaces={"demo": str(project)}, default_workspace="demo", mode="developer",
                       token=config_manager.new_token(), tunnel_mode="none", json_response=True, stateless_http=True)
            tunnel = SimpleNamespace(hostname="", provider="", public_url="", status="off")
            hist = history.History(directory / "state")
            with patch.object(runtime, "config", cfg), patch.object(tools, "HIST"), patch.object(tools, "TUNNEL"), patch.object(tools, "RG", ""), patch.object(config_manager, "STATE_DIR", directory / "state"):
                mcp, count = server.build_mcp(hist, tunnel, "")
                app = server.build_mcp_app(mcp, tunnel)
                with TestClient(app, base_url=f"http://127.0.0.1:{cfg['mcp_port']}") as client:
                    headers = {"Accept": "application/json, text/event-stream", "Authorization": "Bearer " + cfg["token"]}
                    messages = iter(range(1, 100))
                    def request(method, params):
                        response = client.post("/mcp", headers=headers, json={"jsonrpc": "2.0", "id": next(messages), "method": method, "params": params})
                        self.assertEqual(response.status_code, 200, response.text)
                        message = response.json()
                        self.assertNotIn("error", message, message)
                        return message["result"]
                    init = request("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "bridge-regression", "version": "1"}})
                    headers["Mcp-Protocol-Version"] = init["protocolVersion"]
                    ready = client.post("/mcp", headers=headers, json={"jsonrpc": "2.0", "method": "notifications/initialized"})
                    self.assertIn(ready.status_code, (200, 202, 204))
                    registered = {t["name"]: t for t in request("tools/list", {})["tools"]}
                    self.assertEqual(len(registered), count)
                    self.assertIn("expected_preview", registered["apply_patch"]["inputSchema"]["properties"])
                    self.assertTrue({"save_checkpoint", "record_check", "resume_work", "find_references", "kompas_status", "kompas_api_search", "kompas_enum_values", "kompas_document_info", "kompas_export", "kompas_edit_copy"} <= registered.keys())
                    self.assertEqual(set(registered["write_file"]["inputSchema"]["properties"]["mode"]["enum"]), {"rewrite", "append", "create"})
                    def call(name, **args):
                        result = request("tools/call", {"name": name, "arguments": args})
                        self.assertFalse(result.get("isError", False), result)
                        return "\n".join(c.get("text", "") for c in result["content"])
                    proposal = "*** Begin Patch\n*** Update File: notes.txt\n@@\n-before\n+after\n*** End Patch"
                    preview = call("apply_patch", patch=proposal, dry_run=True)
                    token = re.search(r"preview_version: ([0-9a-f]{64})", preview).group(1)
                    self.assertEqual(file.read_bytes(), b"before\n")
                    call("apply_patch", patch=proposal, expected_preview=token)
                    self.assertIn("after", call("read_file", path=file.name))
                    call("undo_change", change_id=hist.list()[0]["id"])
                    self.assertEqual(file.read_bytes(), b"before\n")
                    (project / "shape.py").write_text("class Box:\n    def area(self): return 1\n", encoding="utf-8")
                    (project / "user.py").write_text("from shape import Box\nBox().area()\n", encoding="utf-8")
                    refs = json.loads(call("find_references", definition_path="shape.py", symbol="Box.area"))
                    self.assertEqual(refs["matches"][0]["path"], "user.py")
                    saved = json.loads(call("save_checkpoint", item="box", goal="review area", next_step="run check", files=["shape.py", "user.py"]))
                    (project / "test.log").write_text("PASS", encoding="utf-8")
                    (project / "change.diff").write_text("+Box\n", encoding="utf-8")
                    status = json.loads(call("record_check", item="box", revision=saved["revision"], kind="test", command_label="test", exit_code=0, log="test.log", diff="change.diff"))
                    self.assertEqual(status["status"], "recorded_pass")
                    (project / "shape.py").write_text("# changed outside the bridge\n", encoding="utf-8")
                    self.assertEqual(json.loads(call("resume_work", item="box"))["items"][0]["status"], "stale")


@unittest.skipUnless(os.environ.get("BRIDGE_TEST_REAL_TEX") == "1", "enable BRIDGE_TEST_REAL_TEX for a real TeX build")
class RealLatex(unittest.TestCase):
    def test_real_build_then_failure_in_same_directory(self):
        self.assertTrue(shutil.which("latexmk") and shutil.which("pdflatex"), "install latexmk and pdflatex")
        with tempfile.TemporaryDirectory(prefix="bridge-tex-") as tmp:
            tex = Path(tmp) / "paper.tex"
            def document(body):
                tex.write_text("\\documentclass{article}\n\\begin{document}\n" + body + "\n\\end{document}\n", encoding="utf-8")
            document("First successful build.")
            first = latex.build(tex, "pdflatex", 90)
            self.assertTrue(first["ok"], first)
            self.assertTrue(tex.with_suffix(".pdf").read_bytes().startswith(b"%PDF-"))
            document(r"\UndefinedBridgeTestCommand")
            second = latex.build(tex, "pdflatex", 90)
            self.assertFalse(second["ok"], second)
            self.assertIsNone(second["pdf"])
            self.assertTrue(second["errors"])

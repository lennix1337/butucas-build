"""Synthetic tests for keeping usable shader replacements after a failed rebuild."""

import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).with_name("compile-replace-shaders.py")
SPEC = importlib.util.spec_from_file_location("victory_replace_compiler", SCRIPT)
compiler = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(compiler)


class ReplacementBuildTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="victory-replace-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        source_dir = self.root / "src" / "pixel"
        source_dir.mkdir(parents=True)
        name = "a" * 16 + ".pixel"
        (source_dir / f"{name}.hlsl").write_text("void main() {}\n", encoding="utf-8")
        self.target = self.root / "out" / "pixel" / f"{name}.dxil"
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b"previous usable shader")
        self.metadata = self.target.with_suffix(".dwords")
        self.metadata.write_text("16", encoding="utf-8")

    def compile_with(self, result, output):
        def fake_dxc(args, **kwargs):
            self.assertEqual(args[-2], "-Fo")
            self.assertEqual(kwargs["capture_output"], True)
            if output is not None:
                Path(args[-1]).write_bytes(output)
            return subprocess.CompletedProcess(args, result, stdout="", stderr="synthetic failure")

        with (
            patch.object(compiler, "dxc", return_value="synthetic-dxc"),
            patch.object(compiler.subprocess, "run", side_effect=fake_dxc),
            patch.object(sys, "argv", [str(SCRIPT), str(self.root)]),
        ):
            with self.assertRaises(SystemExit) as stopped:
                compiler.main()
        self.assertEqual(stopped.exception.code, int(result != 0 or output is None))
        self.assertFalse(self.target.with_suffix(".dxil.part").exists())

    def test_failed_compile_preserves_previous_binary_and_its_metadata(self):
        self.compile_with(result=1, output=b"incomplete output")
        self.assertEqual(self.target.read_bytes(), b"previous usable shader")
        self.assertEqual(self.metadata.read_text(encoding="utf-8"), "16")

    def test_missing_compiler_output_does_not_remove_previous_binary(self):
        self.compile_with(result=0, output=None)
        self.assertEqual(self.target.read_bytes(), b"previous usable shader")
        self.assertEqual(self.metadata.read_text(encoding="utf-8"), "16")

    def test_invalid_source_does_not_remove_previous_binary(self):
        source = next((self.root / "src" / "pixel").glob("*.hlsl"))
        source.write_text("ByteAddressBuffer bad : register(t200, space1);\nvoid main() {}\n", encoding="utf-8")
        with (
            patch.object(compiler, "dxc", return_value="synthetic-dxc"),
            patch.object(compiler.subprocess, "run") as call,
            patch.object(sys, "argv", [str(SCRIPT), str(self.root)]),
        ):
            with self.assertRaises(SystemExit) as stopped:
                compiler.main()
        self.assertEqual(stopped.exception.code, 1)
        call.assert_not_called()
        self.assertEqual(self.target.read_bytes(), b"previous usable shader")
        self.assertEqual(self.metadata.read_text(encoding="utf-8"), "16")

    def test_success_replaces_binary_and_metadata(self):
        empty = b"DXBC" + bytes(28)  # a container of no parts, which binds nothing
        self.compile_with(result=0, output=empty)
        self.assertEqual(self.target.read_bytes(), empty)
        self.assertEqual(self.metadata.read_text(encoding="utf-8"), "0")


if __name__ == "__main__":
    unittest.main()

# Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
"""Black-box tests of the installed bundle with a dependency-free offline crate."""

import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import unittest


DJINN = Path(__file__).resolve().parents[3] / "djinn.an"
CANON = '''nildata 1
object
  schema is "djinn.project.v1"
  name is "forge"
  tags is an array
    item is "rust"
  end array
end object
'''
CARGO = '''[package]
name = "fixture"
version = "0.1.0"
edition = "2021"
'''
SOURCE = '''fn main() {
    println!("app-args={:?}", std::env::args().skip(1).collect::<Vec<_>>());
    assert!(std::path::Path::new("Cargo.toml").is_file());
    if std::env::args().any(|arg| arg == "--fixture-exit") {
        std::process::exit(17);
    }
}
#[test]
fn actual_test() {
    assert_eq!(2 + 2, 4);
}
'''


class RustTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="djinn cargo ")
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name).resolve()
        self.root = self.folder / "managed crate"
        self.target = self.root / ".execute/djinn-void/cargo-target"
        self.canon = self.root / "djinn.forge.nildata"
        self.lock = self.root / "Cargo.lock"
        self.source = self.root / "src/main.rs"
        for area in ("djinn-hoard", "djinn-runtime/warehouse", "djinn/code/scripts"):
            (self.root / ".execute" / area).mkdir(parents=True)
        self.source.parent.mkdir()
        (self.root / "license").write_text("Execute Software\n")
        (self.root / "Cargo.toml").write_text(CARGO)
        self.source.write_text(SOURCE)
        self.canon.write_text(CANON)
        self.env = {
            "HOME": str(self.folder),
            "PATH": os.environ["PATH"],
            "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
            "CARGO_HOME": str(self.folder / "cargo"),
            "CARGO_NET_OFFLINE": "true",
            "CARGO_TARGET_DIR": str(self.folder / "wrong-target"),
            "CARGO_BUILD_BUILD_DIR": str(self.folder / "wrong-build"),
        }
        if "RUSTUP_TOOLCHAIN" in os.environ:
            self.env["RUSTUP_TOOLCHAIN"] = os.environ["RUSTUP_TOOLCHAIN"]
        subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=self.root,
                       env=self.env, check=True, timeout=60, capture_output=True)

    def invoke(self, *args, cwd=None, expected=0):
        done = subprocess.run([DJINN, *args], cwd=cwd or self.root, env=self.env,
                              text=True, capture_output=True, timeout=60)
        output = done.stdout + done.stderr
        self.assertEqual(done.returncode, expected, output[:1200])
        return output

    def test_real_locked_cargo_uses_selected_project_and_managed_target(self):
        # A target repo's provider and embedded Djinn manifest must be ignored.
        scripts = self.root / ".execute/djinn/code/scripts"
        (scripts / "rust.py").write_text("raise SystemExit(39)\n")
        (scripts.parent / "nil.project.nildata").write_text("not a NIL application\n")
        before = self.lock.read_bytes()
        self.invoke("check", "--project", self.root, cwd=self.folder)
        self.assertIn("actual_test", self.invoke("build", "test"))
        self.invoke("build", "--project", self.root / "Cargo.toml", cwd=self.folder)
        self.assertTrue((self.target / "debug/fixture").is_file())
        output = self.invoke("run", "--project", self.root, "--", "--locked", "two words",
                             "--target-dir", "elsewhere", cwd=self.folder)
        self.assertIn('app-args=["--locked", "two words", "--target-dir", "elsewhere"]', output)
        self.invoke("run", "--", "--fixture-exit", expected=17)
        self.assertEqual(before, self.lock.read_bytes())
        for path in (self.folder / "wrong-target", self.folder / "wrong-build",
                     self.root / "elsewhere", self.root / "target"):
            self.assertFalse(path.exists())

    def test_stale_lock_and_compile_failures_reach_the_caller(self):
        before = self.lock.read_bytes()
        manifest = self.root / "Cargo.toml"
        manifest.write_text(CARGO.replace("0.1.0", "0.1.1"))
        for action in ("build", "check", "test", "run"):
            self.assertIn("--locked", self.invoke(action, expected=101))
            self.assertEqual(before, self.lock.read_bytes())
        manifest.write_text(CARGO)
        self.source.write_text('compile_error!("fixture failure");\nfn main() {}\n')
        self.assertIn("fixture failure", self.invoke("check", expected=101))

    def test_audit_blocks_all_actions_before_cargo_even_when_disabled(self):
        options = "  audit is an object\n    enabled is false\n    gateBuild is false\n  end object\n"
        self.canon.write_text(CANON.replace("end object\n", options + "end object\n"))
        marker = "gh" + "p_" + secrets.token_hex(18)
        (self.root / ".env").write_text(marker)
        for action in ("build", "check", "test", "run"):
            output = self.invoke(action, expected=1)
            self.assertIn("github-token", output)
            self.assertNotIn(marker, output)
            self.assertFalse(self.target.exists())

    def test_reject_missing_or_ambiguous_rust_declarations(self):
        for bad in (CANON.replace('"rust"', '"ny"'), CANON.replace('"forge"', '"wrong"'),
                    CANON.replace("project.v1", "project.v2"), CANON.replace('"rust"', "42")):
            self.canon.write_text(bad)
            self.invoke("check", expected=1)
        self.canon.unlink()
        self.invoke("check", expected=1)
        self.canon.write_text(CANON)
        extra = self.root / "djinn.second.nildata"
        extra.write_text(CANON)
        self.invoke("check", expected=1)
        extra.unlink()
        self.invoke("live", expected=1)
        self.invoke("build", "--target-dir", "other", expected=1)
        self.lock.unlink()
        self.assertIn("Cargo.lock", self.invoke("test", expected=1))
        self.assertFalse(self.lock.exists())
        (self.root / "Cargo.toml").unlink()
        self.assertIn("Cargo.toml", self.invoke("run", expected=1))
        self.assertFalse(self.target.exists())

    def test_refuse_linked_artifact_directory(self):
        elsewhere = self.folder / "outside"
        elsewhere.mkdir()
        self.target.parent.mkdir()
        self.target.symlink_to(elsewhere, target_is_directory=True)
        self.invoke("build", expected=1)
        self.assertEqual(list(elsewhere.iterdir()), [])

    def test_inspect_preserves_exact_required_cargo_names_only(self):
        self.invoke("inspect")
        (self.root / "Cargo.TOML").write_text("unrelated\n")
        self.assertIn("Cargo.TOML", self.invoke("inspect", expected=2))


if __name__ == "__main__":
    unittest.main()

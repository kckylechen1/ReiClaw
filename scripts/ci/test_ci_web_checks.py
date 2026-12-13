import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
PRE_PUSH = Path("scripts/dev/pre-push.sh")


class WebChecksTests(unittest.TestCase):
    def test_pre_push_matches_hosted_web_checks_and_propagates_failures(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        after_policy = workflow.split("\n  policy:\n", 1)[1]
        policy = re.split(r"(?m)^  [\w-]+:$", after_policy, maxsplit=1)[0]
        commands = []
        for step in re.split(r"(?m)^      - ", policy):
            lines = step.splitlines()
            if "        working-directory: web" in lines:
                self.assertIn("        if: ${{ !cancelled() && needs.changes.outputs.web == 'true' }}", lines)
                command = re.search(r"(?m)^        run: (npm .+)$", step)
                self.assertIsNotNone(command)
                commands.append(command.group(1))

        for command in ("npm ci", "npm run build", "npm run build:client"):
            self.assertIn(command, commands)
        self.assertTrue(any(command.startswith("npm run test:") for command in commands))

        with tempfile.TemporaryDirectory() as directory:
            fixture = Path(directory).resolve()
            for name in ("bin", "scripts/dev", "scripts/ci", "web"):
                (fixture / name).mkdir(parents=True)
            shutil.copy(ROOT / PRE_PUSH, fixture / PRE_PUSH)
            for path in (
                "bin/git",
                "bin/python3",
                "scripts/dev/cargo-local.sh",
                "scripts/ci/provider_dispatch_gate.sh",
                "scripts/ci/docs_quality_gate.sh",
                "scripts/ci/docs_links_gate.sh",
            ):
                stub = fixture / path
                stub.write_text("#!/usr/bin/env bash\nexit 0\n")
                stub.chmod(0o755)
            npm = fixture / "bin/npm"
            npm.write_text(
                '#!/usr/bin/env bash\n'
                '[[ "$PWD" == "$WEB_CHECK_DIR" ]] || exit 2\n'
                'echo "npm $*" >> "$WEB_CHECK_TRACE"\n'
                '[[ "npm $*" != "$WEB_CHECK_FAILURE" ]] || exit 17\n'
            )
            npm.chmod(0o755)
            trace = fixture / "trace"
            env = dict(
                os.environ,
                PATH=f"{fixture / 'bin'}{os.pathsep}{os.environ['PATH']}",
                WEB_CHECK_DIR=str(fixture / "web"),
                WEB_CHECK_TRACE=str(trace),
            )

            for failed_at, failure in enumerate([*commands, ""]):
                with self.subTest(failure=failure):
                    trace.write_text("")
                    result = subprocess.run(
                        ["bash", str(PRE_PUSH), "--base", "a" * 40, "--web"],
                        cwd=fixture, env=dict(env, WEB_CHECK_FAILURE=failure),
                        capture_output=True, text=True, check=False,
                    )
                    self.assertEqual(result.returncode, 17 if failure else 0, result.stdout + result.stderr)
                    self.assertEqual(trace.read_text().splitlines(), commands[:failed_at + 1])
                    if failure:
                        self.assertIn(f"+ {failure}\n", result.stdout)


if __name__ == "__main__":
    unittest.main()

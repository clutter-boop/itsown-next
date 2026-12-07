import json
import os
from pathlib import Path
import shutil
import subprocess
import unittest


SCRIPT = Path(__file__).resolve().with_name("warp-submit.ps1")
PWSH = shutil.which("pwsh")
CARGO_PROBE = r"""
function cargo {
    $global:CargoArguments = $args
    $global:LASTEXITCODE = 0
}
$options = ConvertFrom-Json $env:WARP_OPTIONS -AsHashtable
try {
    & $env:WARP_SCRIPT @options
    throw 'The script must reject missing Cargo artifacts'
} catch {
    if ($_.Exception.Message -ne 'Cargo did not report the larp-gpu test executable') { throw }
    ConvertTo-Json -Compress -InputObject $global:CargoArguments
}
"""


@unittest.skipUnless(PWSH, "PowerShell is not installed")
class WarpSubmitTests(unittest.TestCase):
    def test_build_selection_preserves_release_profile_and_baseline_comparisons(self):
        for options, selection in (
            ({}, ["-p", "larp-gpu"]),
            ({"Workspace": True}, ["--workspace"]),
            ({"Workspace": True, "Baseline": "comparison"}, ["-p", "larp-gpu"]),
        ):
            with self.subTest(options=options):
                result = subprocess.run(
                    [PWSH, "-NoProfile", "-NonInteractive", "-Command", CARGO_PROBE],
                    env=dict(os.environ, WARP_SCRIPT=str(SCRIPT), WARP_OPTIONS=json.dumps(options)),
                    text=True, capture_output=True, timeout=30,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(
                    json.loads(result.stdout),
                    ["+stable-x86_64-pc-windows-msvc", "test", "--release", "--locked",
                     *selection, "--lib", "--no-run", "--message-format=json"],
                )

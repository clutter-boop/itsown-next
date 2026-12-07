import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
import zipfile


TOOLS = Path(__file__).resolve().parent
PWSH = shutil.which("pwsh")
SCRIPT = r"""
$ErrorActionPreference = 'Stop'
function cargo {
    if ($args -notcontains '--workspace' -or $args -notcontains '--no-run') {
        throw "Unexpected Cargo arguments: $args"
    }
    $global:LASTEXITCODE = 0
    foreach ($test in @('warp_stability', 'warp_perf', 'warp_corpus_replay')) {
        @{
            reason = 'compiler-artifact'
            executable = Join-Path $env:WARP_FIXTURE "$test/test.exe"
            target = @{ name = $test }
        } | ConvertTo-Json -Compress
    }
}
function Invoke-WebRequest($Uri, $OutFile) {
    $archive = ($Uri -split '/')[-1]
    Write-Output "Download $archive"
    Copy-Item -LiteralPath (Join-Path $env:WARP_FIXTURE $archive) -Destination $OutFile
}
& (Join-Path $env:WARP_TOOLS install-test-warp.ps1) -Workspace -PackageCache (Join-Path $env:WARP_FIXTURE cache)
"""


@unittest.skipUnless(PWSH, "PowerShell is not installed")
class InstallTestWarpTests(unittest.TestCase):
    def test_pinned_packages_are_reused_and_copied_beside_each_executable(self):
        packages = json.loads((TOOLS / "test-warp-packages.json").read_text())
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for package in packages:
                archive = root / f"{package['Id']}.{package['Version']}.nupkg"
                with zipfile.ZipFile(archive, "w") as bundle:
                    for dll in package["Files"]:
                        bundle.writestr(f"build/native/bin/x64/{dll}", f"x64:{dll}")

            def provision():
                result = subprocess.run(
                    [PWSH, "-NoProfile", "-NonInteractive", "-Command", SCRIPT],
                    env=dict(os.environ, WARP_FIXTURE=tmp, WARP_TOOLS=str(TOOLS)),
                    text=True, capture_output=True, timeout=60,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                return result.stdout

            first = provision()
            self.assertEqual(first.count("Download "), len(packages), first)
            for package in packages:
                (root / f"{package['Id']}.{package['Version']}.nupkg").unlink()
            tests = ("warp_stability", "warp_perf", "warp_corpus_replay")
            for test in tests:
                shutil.rmtree(root / test)

            second = provision()
            self.assertEqual(second.count("Cache hit for "), len(packages), second)
            self.assertNotIn("Download ", second)
            for package in packages:
                for dll in package["Files"]:
                    for test in tests:
                        self.assertEqual(
                            (root / test / "D3D12" / dll).read_text(), f"x64:{dll}",
                        )

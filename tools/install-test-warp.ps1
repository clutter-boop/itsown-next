param(
    [string]$Toolchain,
    [switch]$Workspace,
    [string]$PackageCache
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

# Agility loads relative to each executable, not the checkout. Ask Cargo for
# the paths so this works with both its old and new build directory layouts.
$cargoArgs = @()
if ($Toolchain) {
    $cargoArgs += "+$Toolchain"
}
$tests = @('warp_stability', 'warp_perf', 'warp_corpus_replay')
$cargoArgs += @('test', '--release', '--locked', '--no-run', '--message-format=json')
if ($Workspace) {
    $cargoArgs += '--workspace'
} else {
    $cargoArgs += @('-p', 'larp-shader', '--features', 'host')
}
foreach ($test in $tests) {
    $cargoArgs += @('--test', $test)
}
$artifacts = & {
    # Windows PowerShell can wrap native stderr as non-terminating errors;
    # Cargo's status and warning lines do not mean the build failed.
    $ErrorActionPreference = 'Continue'
    & cargo @cargoArgs
}
if ($LASTEXITCODE -ne 0) {
    $artifacts | ForEach-Object { (ConvertFrom-Json -InputObject $_).message.rendered }
    throw 'Could not build the WARP test executables'
}
$found = @{}
foreach ($line in $artifacts) {
    $artifact = ConvertFrom-Json -InputObject $line
    if ($artifact.reason -eq 'compiler-artifact' -and $artifact.executable -and $artifact.target.name -in $tests) {
        $found[$artifact.target.name] = Split-Path -Parent $artifact.executable
    }
}
foreach ($test in $tests) {
    if (!$found.ContainsKey($test)) {
        throw "Cargo did not report an executable for $test"
    }
}
$destinations = @($found.Values | Sort-Object -Unique | ForEach-Object {
    (New-Item -ItemType Directory -Force (Join-Path $_ 'D3D12')).FullName
})

# Windows Server 2022's system WARP only exposes SM 6.2. Keep the
# redistributable runtime and matching debug layers private to the tests.
$packages = Get-Content -LiteralPath (Join-Path $PSScriptRoot test-warp-packages.json) -Raw | ConvertFrom-Json
$scratch = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
if (!$PackageCache) {
    $PackageCache = Join-Path $scratch runtime
}
try {
    foreach ($package in $packages) {
        $id, $version = $package.Id, $package.Version
        $cached = Join-Path $PackageCache "$id.$version"
        $missing = $package.Files | Where-Object { !(Test-Path -LiteralPath (Join-Path $cached $_) -PathType Leaf) }
        if ($missing) {
            $archive = Join-Path $scratch "$id.zip"
            $contents = Join-Path $scratch $id
            Invoke-WebRequest -Uri "https://api.nuget.org/v3-flatcontainer/$id/$version/$id.$version.nupkg" -OutFile $archive
            Expand-Archive -LiteralPath $archive -DestinationPath $contents
            New-Item -ItemType Directory -Force $cached | Out-Null
            foreach ($dll in $package.Files) {
                Copy-Item -LiteralPath (Join-Path $contents "build/native/bin/x64/$dll") -Destination $cached -Force
            }
        } else {
            Write-Output "Cache hit for $id $version"
        }
        foreach ($dll in $package.Files) {
            foreach ($destination in $destinations) {
                Copy-Item -LiteralPath (Join-Path $cached $dll) -Destination $destination -Force
            }
        }
        Write-Output "Provisioned $id $version in $($destinations -join ', ')"
    }
} finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force
}

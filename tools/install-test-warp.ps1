param(
    [string]$Toolchain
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
$cargoArgs += @('test', '--release', '--locked', '-p', 'larp-shader', '--features', 'host', '--no-run', '--message-format=json')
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
$packages = @(
    @{ Id = 'microsoft.direct3d.warp'; Version = '1.0.23'; Files = @('d3d10warp.dll') }
    @{ Id = 'microsoft.direct3d.d3d12'; Version = '1.621.0'; Files = @('D3D12Core.dll', 'd3d12SDKLayers.dll') }
)
$scratch = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
try {
    foreach ($package in $packages) {
        $id, $version = $package.Id, $package.Version
        $archive = Join-Path $scratch "$id.zip"
        $contents = Join-Path $scratch $id
        Invoke-WebRequest -Uri "https://api.nuget.org/v3-flatcontainer/$id/$version/$id.$version.nupkg" -OutFile $archive
        Expand-Archive -LiteralPath $archive -DestinationPath $contents
        foreach ($dll in $package.Files) {
            foreach ($destination in $destinations) {
                Copy-Item (Join-Path $contents "build/native/bin/x64/$dll") $destination -Force
            }
        }
        Write-Output "Provisioned $id $version in $($destinations -join ', ')"
    }
} finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force
}

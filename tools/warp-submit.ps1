param([string]$Toolchain = 'stable-x86_64-pc-windows-msvc')

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

# Stage a single test executable, so the pinned runtimes cannot change which
# D3D12 DLLs the launcher or the independent shader tests see.
$messages = cargo "+$Toolchain" test --release --locked -p larp-gpu --lib --no-run --message-format=json
if ($LASTEXITCODE -ne 0) {
    $messages | ForEach-Object { ($_ | ConvertFrom-Json).message.rendered } | Where-Object { $_ }
    throw 'Could not build the larp-gpu test executable'
}
$exe = ($messages | ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'larp_gpu' -and $_.profile.test }).executable
if (!$exe) { throw 'Cargo did not report the larp-gpu test executable' }

$stage = Join-Path (Split-Path (Split-Path $exe)) 'warp-submit'
New-Item -ItemType Directory -Force (Join-Path $stage 'WARP'), (Join-Path $stage 'D3D12') | Out-Null
Copy-Item $exe (Join-Path $stage 'warp-submit.exe') -Force

function Stage-Package($Id, $Version, $Subdir, $Files) {
    $archive = Join-Path $stage "$Id.$Version.zip"
    $url = "https://api.nuget.org/v3-flatcontainer/$Id/$Version/$Id.$Version.nupkg"
    if (!(Test-Path $archive)) {
        Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile "$archive.download" -TimeoutSec 120
        Move-Item "$archive.download" $archive -Force
    }
    $expanded = Join-Path $stage "$Id.$Version"
    Expand-Archive $archive $expanded -Force
    foreach ($file in $Files) {
        Copy-Item (Join-Path $expanded "build/native/bin/x64/$file") (Join-Path $stage $Subdir) -Force
    }
}

Stage-Package 'microsoft.direct3d.warp' '1.0.23' 'WARP' @('d3d10warp.dll')
Stage-Package 'microsoft.direct3d.d3d12' '1.621.0' 'D3D12' @('D3D12Core.dll', 'd3d12SDKLayers.dll')
$repeats = 8
for ($attempt = 1; $attempt -le $repeats; $attempt++) {
    $variants = if ($attempt % 2 -eq 1) { @('off', 'on') } else { @('on', 'off') }
    foreach ($variant in $variants) {
        if ($variant -eq 'off') {
            $env:LARP_REUSE_DEFERRED_LOCKS = '0'
        } else {
            Remove-Item Env:LARP_REUSE_DEFERRED_LOCKS -ErrorAction SilentlyContinue
        }
        Write-Host "Deferred-lock A/B $variant, attempt $attempt/$repeats"
        & (Join-Path $stage 'warp-submit.exe') --ignored --exact warp_submit::submission_paths --nocapture
        if ($LASTEXITCODE -ne 0) { throw "larp-gpu WARP submission test failed: $variant on attempt $attempt" }
    }
}

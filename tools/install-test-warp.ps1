param(
    [string]$DependencyDirectory = (Join-Path $PSScriptRoot '../target/release/deps')
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

# Windows Server 2022's system WARP only exposes SM 6.2. Keep the
# redistributable runtime and matching debug layers private to the tests.
$packages = @(
    @{ Id = 'microsoft.direct3d.warp'; Version = '1.0.23'; Files = @('d3d10warp.dll') }
    @{ Id = 'microsoft.direct3d.d3d12'; Version = '1.621.0'; Files = @('D3D12Core.dll', 'd3d12SDKLayers.dll') }
)
$sdk = New-Item -ItemType Directory -Force (Join-Path $DependencyDirectory 'D3D12')
$scratch = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
try {
    foreach ($package in $packages) {
        $id, $version = $package.Id, $package.Version
        $archive = Join-Path $scratch "$id.zip"
        $contents = Join-Path $scratch $id
        Invoke-WebRequest -Uri "https://api.nuget.org/v3-flatcontainer/$id/$version/$id.$version.nupkg" -OutFile $archive
        Expand-Archive -LiteralPath $archive -DestinationPath $contents
        foreach ($dll in $package.Files) {
            Copy-Item (Join-Path $contents "build/native/bin/x64/$dll") $sdk.FullName -Force
        }
        Write-Output "Provisioned $id $version for x64 WARP tests"
    }
} finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force
}

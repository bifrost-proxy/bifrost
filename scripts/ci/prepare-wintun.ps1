param([Parameter(Mandatory)][string]$Target)
$ErrorActionPreference = 'Stop'
$arch = switch ($Target) {
    'aarch64-pc-windows-msvc' { 'arm64' }
    'x86_64-pc-windows-msvc' { 'amd64' }
    default { throw 'Unsupported Wintun target' }
}
$zip = Join-Path $env:RUNNER_TEMP 'wintun.zip'
$root = Join-Path $env:RUNNER_TEMP 'bifrost-driver'
Invoke-WebRequest https://www.wintun.net/builds/wintun-0.14.1.zip -OutFile $zip
if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne '07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51') {
    throw 'Wrong Wintun digest'
}
Expand-Archive $zip -DestinationPath $root -Force
$dll = Join-Path $root "wintun/bin/$arch/wintun.dll"
if ((Get-AuthenticodeSignature $dll).Status -ne 'Valid') { throw 'Invalid Wintun signature' }
Add-Content -Path $env:GITHUB_ENV -Value "BIFROST_WINTUN_DLL=$dll"

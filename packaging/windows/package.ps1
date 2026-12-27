param(
  [string]$Binary = "target\release\pi-coding-agent-desktop.exe",
  [string]$OutDir = "dist"
)

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$appId = "pi-coding-agent-desktop"

$cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargoToml -match '(?ms)^\[package\].*?^version\s*=\s*"([^"]+)"') {
  $Version = $Matches[1]
} else {
  throw "Unable to read package version from Cargo.toml"
}

if (-not [System.IO.Path]::IsPathRooted($Binary)) {
  $Binary = Join-Path $root $Binary
}
if (-not [System.IO.Path]::IsPathRooted($OutDir)) {
  $OutDir = Join-Path $root $OutDir
}
if (-not (Test-Path $Binary)) {
  throw "Release binary not found: $Binary"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$stage = Join-Path $OutDir "windows-stage"
if (Test-Path $stage) {
  Remove-Item -Recurse -Force $stage
}
New-Item -ItemType Directory -Force -Path (Join-Path $stage "extensions\pi-desktop-bridge\src") | Out-Null
Copy-Item $Binary (Join-Path $stage "$appId.exe")
Copy-Item (Join-Path $root "assets\icons\app\$appId.ico") (Join-Path $stage "$appId.ico")
Copy-Item (Join-Path $root "README.md") (Join-Path $stage "README.md")
Copy-Item (Join-Path $root "extensions\pi-desktop-bridge\package.json") (Join-Path $stage "extensions\pi-desktop-bridge\package.json")
Copy-Item (Join-Path $root "extensions\pi-desktop-bridge\src\*") (Join-Path $stage "extensions\pi-desktop-bridge\src\") -Recurse

$numbers = [regex]::Matches($Version, "\d+") | ForEach-Object { $_.Value }
$parts = @($numbers | Select-Object -First 4)
while ($parts.Count -lt 4) { $parts += "0" }
$Version4 = $parts -join "."

$iscc = $null
$isccCmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue | Select-Object -First 1
if ($isccCmd) {
  $iscc = $isccCmd.Source
}
if (-not $iscc) {
  foreach ($candidate in @(
      "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
      "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
      "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )) {
    if ($candidate -and (Test-Path $candidate)) {
      $iscc = $candidate
      break
    }
  }
}
if (-not $iscc) {
  throw "Inno Setup 6 (ISCC.exe) not found. Install Inno Setup 6 before packaging."
}

$outputBase = "$appId-$Version-windows-x64-setup"
$iss = Join-Path $PSScriptRoot "installer.iss"
$icon = Join-Path $root "assets\icons\app\$appId.ico"
& $iscc "/DAppVersion=$Version" "/DVersion4=$Version4" "/DStageDir=$stage" "/DOutputDir=$OutDir" "/DOutputBaseFilename=$outputBase" "/DIconFile=$icon" $iss
if ($LASTEXITCODE -ne 0) {
  throw "ISCC failed with exit code $LASTEXITCODE"
}
Write-Host "Windows installer written to $(Join-Path $OutDir "$outputBase.exe")"

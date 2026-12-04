param(
    [switch]$Debug,
    [string]$Target = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Set-Location $RepoRoot

$BuildProfile = if ($Debug) { "dev" } else { "release" }
$BinaryFolder = if ($Debug) { "debug" } else { "release" }

# Proactively locate fxc.exe for gpui-pre-windows release shader compilation (including ARM64 hosts
# where older Windows SDK installs may only ship x64\fxc.exe, which runs via Prism emulation).
if (-not $env:GPUI_FXC_PATH) {
    $kitsBin = "C:\Program Files (x86)\Windows Kits\10\bin"
    if (Test-Path $kitsBin) {
        $versions = Get-ChildItem -Path $kitsBin -Directory |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending
        $preferredArches = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { @("arm64", "x64") } else { @("x64", "arm64") }
        foreach ($v in $versions) {
            foreach ($a in $preferredArches) {
                $candidate = Join-Path $v.FullName "$a\fxc.exe"
                if (Test-Path $candidate) {
                    $env:GPUI_FXC_PATH = $candidate
                    break
                }
            }
            if ($env:GPUI_FXC_PATH) { break }
        }
    }
}

$remapFlags = "--remap-path-prefix=$RepoRoot=. --remap-path-prefix=$env:USERPROFILE=~"
if ($env:RUSTFLAGS) {
    $env:RUSTFLAGS = "$env:RUSTFLAGS $remapFlags"
} else {
    $env:RUSTFLAGS = $remapFlags
}

$cargoArgs = @("build", "--locked", "--profile", $BuildProfile)
if ($Target) {
    $cargoArgs += @("--target", $Target)
    $BinaryPath = Join-Path $RepoRoot "target\$Target\$BinaryFolder\kindle-thing.exe"
    $ArchLabel = switch ($Target) {
        "x86_64-pc-windows-msvc"  { "amd64" }
        "aarch64-pc-windows-msvc" { "aarch64" }
        default                   { $Target }
    }
} else {
    $BinaryPath = Join-Path $RepoRoot "target\$BinaryFolder\kindle-thing.exe"
    $ArchLabel = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "aarch64" } else { "amd64" }
}

& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE"
}

$StageDir = Join-Path $RepoRoot "target\Kindle-Thing-windows-$ArchLabel"
if (Test-Path $StageDir) {
    Remove-Item -Recurse -Force $StageDir
}
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

$StagedExe = Join-Path $StageDir "kindle-thing.exe"
Copy-Item $BinaryPath $StagedExe

# Embed AppIcon.ico as RT_GROUP_ICON #1 without disturbing gpui-pre's RT_MANIFEST #1.
$python = Get-Command python -ErrorAction SilentlyContinue
if (-not $python) { $python = Get-Command python3 -ErrorAction SilentlyContinue }
if ($python) {
    & $python.Source (Join-Path $RepoRoot "scripts\embed-win-icon.py") $StagedExe (Join-Path $RepoRoot "assets\AppIcon.ico")
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to embed Windows icon"
    }
} else {
    Write-Warning "Python not found; skipping Windows icon embedding."
}

Copy-Item (Join-Path $RepoRoot "README.md") (Join-Path $StageDir "README.txt")

$DistDir = Join-Path $RepoRoot "dist"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
$ZipPath = Join-Path $DistDir "Kindle-Thing-windows-$ArchLabel.zip"
if (Test-Path $ZipPath) {
    Remove-Item -Force $ZipPath
}
Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -Force
Write-Output $ZipPath

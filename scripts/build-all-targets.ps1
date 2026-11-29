param(
    [ValidateSet("windows-x64", "linux-x64", "macos-x64", "macos-arm64")]
    [string[]]$Targets = @("windows-x64", "linux-x64", "macos-x64"),
    [ValidateRange(1, 16)]
    [int]$Jobs = 2,
    [string]$WslDistro = "Colab1",
    [switch]$SkipDependencyInstall
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$ReleaseDir = "G:\Dx\release"
$LogDir = "G:\Temp\UserTemp\opencode\dx-code-builds"
$MinimumFreeBytes = 12GB

New-Item -ItemType Directory -Force -Path $ReleaseDir, $LogDir | Out-Null
Set-Location -LiteralPath $RepoRoot

$dirty = @(git status --porcelain)
if ($dirty.Count -gt 0) {
    throw "Working tree must be clean before a release build. Commit or stash the current changes first."
}

$commit = (git rev-parse HEAD).Trim()
$shortCommit = (git rev-parse --short HEAD).Trim()
Write-Host "DX Code local release build" -ForegroundColor Cyan
Write-Host "Repository: $RepoRoot"
Write-Host "Commit: $shortCommit"
Write-Host "Targets: $($Targets -join ', ')"
Write-Host "Jobs: $Jobs"

function Assert-DiskSpace([string]$Target) {
    $free = (Get-PSDrive -Name G).Free
    if ($free -lt $MinimumFreeBytes) {
        throw "Not enough free space on G: for $Target. Need at least 12 GB; $([math]::Round($free / 1GB, 2)) GB free."
    }
    Write-Host ("Free space on G: {0:N2} GB" -f ($free / 1GB))
}

function Invoke-Logged([string]$Name, [scriptblock]$Body) {
    $log = Join-Path $LogDir "$Name.log"
    Write-Host "`n=== $Name ===" -ForegroundColor Cyan
    Write-Host "Log: $log"
    # Windows PowerShell 5.1 turns native stderr into ErrorRecord objects when
    # ErrorActionPreference is Stop. Build tools legitimately write progress to
    # stderr, so capture it and decide success from the native exit code.
    $ErrorActionPreference = "Continue"
    & $Body *> $log
    $code = $LASTEXITCODE
    $ErrorActionPreference = "Stop"
    if ($code -ne 0) {
        Get-Content -LiteralPath $log -Tail 80
        throw "$Name failed with exit code $code. See $log"
    }
    Get-Content -LiteralPath $log -Tail 8
}

function Write-WindowsManifest([string]$Artifact, [string]$Command) {
    $hash = (Get-FileHash -LiteralPath $Artifact -Algorithm SHA256).Hash.ToLowerInvariant()
    $item = Get-Item -LiteralPath $Artifact
    $manifest = [ordered]@{
        artifact      = $item.Name
        commit        = $commit
        target        = "x86_64-pc-windows-msvc"
        built_utc     = [DateTime]::UtcNow.ToString("yyyy-MM-ddTHH:mm:ssZ")
        bytes         = $item.Length
        sha256        = $hash
        signed        = $false
        command       = $Command
    }
    $manifest | ConvertTo-Json | Set-Content -LiteralPath "$Artifact.json" -Encoding utf8
    "$hash  $($item.Name)" | Set-Content -LiteralPath "$Artifact.sha256" -Encoding ascii
}

foreach ($target in $Targets) {
    Assert-DiskSpace $target

    switch ($target) {
        "windows-x64" {
            Invoke-Logged "windows-x64" {
                $env:CARGO_INCREMENTAL = "0"
                $env:CARGO_NET_GIT_FETCH_WITH_CLI = "true"
                cargo build -p zed --release --bin dx-code --locked -j $Jobs
            }
            $source = Join-Path $RepoRoot "target\release\dx-code.exe"
            $dest = Join-Path $ReleaseDir "dx-code-windows-x64.exe"
            Copy-Item -LiteralPath $source -Destination $dest -Force
            $loader = Join-Path $RepoRoot "target\release\WebView2Loader.dll"
            if (Test-Path -LiteralPath $loader) {
                Copy-Item -LiteralPath $loader -Destination (Join-Path $ReleaseDir "WebView2Loader.dll") -Force
            }
            Write-WindowsManifest $dest "cargo build -p zed --release --bin dx-code --locked -j $Jobs"
            Write-Host "Installed: $dest" -ForegroundColor Green
        }
        "linux-x64" {
            $wslRepo = (& wsl -d $WslDistro -- wslpath -a ($RepoRoot -replace '\\', '/')).Trim()
            if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($wslRepo)) {
                throw "Could not resolve the repository path inside WSL."
            }
            $skip = if ($SkipDependencyInstall) { 1 } else { 0 }
            Invoke-Logged "linux-x64" {
                wsl -d $WslDistro -- bash "$wslRepo/scripts/build-linux-wsl.sh" $Jobs $skip
            }
            $dest = Join-Path $ReleaseDir "dx-code-linux-x64"
            if (-not (Test-Path -LiteralPath $dest)) { throw "Linux artifact was not installed: $dest" }
            Write-Host "Installed: $dest" -ForegroundColor Green
        }
        "macos-x64" {
            $wslRepo = (& wsl -d $WslDistro -- wslpath -a ($RepoRoot -replace '\\', '/')).Trim()
            if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($wslRepo)) {
                throw "Could not resolve the repository path inside WSL."
            }
            Invoke-Logged "macos-x64" {
                wsl -d $WslDistro -- bash "$wslRepo/scripts/build-macos-wsl.sh" x86_64-apple-darwin $Jobs
            }
            $dest = Join-Path $ReleaseDir "dx-code-macos-x64"
            if (-not (Test-Path -LiteralPath $dest)) { throw "macOS artifact was not installed: $dest" }
            Write-Host "Installed unsigned macOS binary: $dest" -ForegroundColor Green
        }
        "macos-arm64" {
            $wslRepo = (& wsl -d $WslDistro -- wslpath -a ($RepoRoot -replace '\\', '/')).Trim()
            if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($wslRepo)) {
                throw "Could not resolve the repository path inside WSL."
            }
            Invoke-Logged "macos-arm64" {
                wsl -d $WslDistro -- bash "$wslRepo/scripts/build-macos-wsl.sh" aarch64-apple-darwin $Jobs
            }
            $dest = Join-Path $ReleaseDir "dx-code-macos-arm64"
            if (-not (Test-Path -LiteralPath $dest)) { throw "macOS arm64 artifact was not installed: $dest" }
            Write-Host "Installed unsigned macOS arm64 binary: $dest" -ForegroundColor Green
        }
    }
}

Write-Host "`nArtifacts in $ReleaseDir" -ForegroundColor Cyan
Get-ChildItem -LiteralPath $ReleaseDir -Filter "dx-code-*" |
    Sort-Object Name |
    Select-Object Name, @{n = "MB"; e = { [math]::Round($_.Length / 1MB, 2) } }, LastWriteTime |
    Format-Table -AutoSize

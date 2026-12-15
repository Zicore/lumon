<#
.SYNOPSIS
    Builds the Linux runner in WSL, copies it to a Linux host with scp and runs a test there.

.EXAMPLE
    .\scripts\runner-to-linux.ps1 -Target user@host
    .\scripts\runner-to-linux.ps1 -Target user@host -Seconds 300 -Record
    .\scripts\runner-to-linux.ps1 -Target user@host -NoBuild -NoRun

.NOTES
    Requires WSL with Rust (rustup in the home directory) and a C compiler,
    OpenSSH on Windows (scp and ssh), and SSH access to the target account.
    The script copies only ~/mon-runner. With -Record, it also writes recordings
    to ~/mon-runner-recording. It installs no services and needs no extra privileges.
#>
param(
    # SSH and scp target, such as user@host or a host from ~/.ssh/config.
    [Parameter(Mandatory = $true)][string]$Target,
    # Test duration in seconds.
    [int]$Seconds = 60,
    # Interval between status lines.
    [int]$Every = 10,
    # WSL distribution to build in.
    [string]$Distro = "Ubuntu-24.04",
    # Keep a bounded recording on the target during the test.
    [switch]$Record,
    # Reuse an existing build.
    [switch]$NoBuild,
    # Copy without running the test.
    [switch]$NoRun
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot

function Invoke-Checked([string]$what, [scriptblock]$command) {
    & $command
    if ($LASTEXITCODE -ne 0) {
        throw "$what failed (exit code $LASTEXITCODE)"
    }
}

# Convert the repository path to a WSL path.
$linuxRepo = (wsl.exe -d $Distro -- wslpath -a ($repo -replace '\\', '/')).Trim()
# Keep the WSL build separate from the Windows build.
$targetDir = '$HOME/monitor-target'

if (-not $NoBuild) {
    Write-Host "Building mon-runner in WSL ($Distro) ..."
    Invoke-Checked "Build" {
        wsl.exe -d $Distro --cd $linuxRepo -- bash -lc "CARGO_TARGET_DIR=$targetDir ~/.cargo/bin/cargo build --release --locked -p mon-runner"
    }
}

$binary = (wsl.exe -d $Distro -- bash -lc "wslpath -w $targetDir/release/mon-runner").Trim()
if (-not (Test-Path $binary)) {
    throw "Build not found at $binary"
}

Write-Host "Copying to ${Target}:mon-runner ..."
Invoke-Checked "scp" { scp.exe $binary "${Target}:mon-runner" }
Invoke-Checked "chmod" { ssh.exe $Target "chmod +x ~/mon-runner && ~/mon-runner --version" }

if (-not $NoRun) {
    $arguments = "--seconds $Seconds --every $Every"
    if ($Record) {
        $arguments += " --record ~/mon-runner-recording"
    }
    Write-Host "Testing on ${Target}: mon-runner $arguments"
    # Allocate a terminal so Ctrl+C stops the remote process.
    Invoke-Checked "Test run" { ssh.exe -t $Target "uname -sr; . /etc/os-release && echo `$PRETTY_NAME; ~/mon-runner $arguments" }
}

<#
.SYNOPSIS
    Installs, updates or removes the Linux runner as a systemd service.
    Can also pair it with this computer or show its status.

.EXAMPLE
    .\scripts\runner-service.ps1 -Target user@host                 # Install or update
    .\scripts\runner-service.ps1 -Target user@host -Action Pair    # Use an invitation from the app
    .\scripts\runner-service.ps1 -Target user@host -Action Status
    .\scripts\runner-service.ps1 -Target user@host -Action Remove
    .\scripts\runner-service.ps1 -Target user@host -Action Remove -Purge

.NOTES
    Setup and removal prompt once for the sudo password on the target host.
    The service runs as the dedicated mon-runner system user without extra privileges
    (see packaging/linux/mon-runner.service). It records under /var/lib/mon-runner.
    The script creates a temporary setup directory on the target and removes it
    when the operation finishes.

    Run with -Action Pair first. In the app, go to Settings → Extensions →
    Remote computers, select Add computer… and then Copy. The script reads the
    invitation from the clipboard and clears it. The invitation stays out of
    command arguments, shell history and logs. The script uses this computer's
    address as seen by the SSH server unless you specify -HubAddress.
    Approve the computer only if the key in the app matches the runner log.
#>
param(
    [Parameter(Mandatory = $true)][string]$Target,
    [ValidateSet("Install", "Pair", "Status", "Remove")][string]$Action = "Install",
    # Set the hub address as seen by the target if SSH takes a different route.
    [string]$HubAddress,
    # Also delete recordings and the system user when removing the service.
    [switch]$Purge,
    # Adopt a compatible mon-runner account created outside this installer.
    [switch]$AdoptAccount,
    # Reuse an existing build.
    [switch]$NoBuild,
    [string]$Distro = "Ubuntu-24.04"
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$packaging = Join-Path $repo "packaging/linux"

# Stop at the first failed step.
function Invoke-Checked([string]$what, [scriptblock]$command) {
    $output = & $command
    if ($LASTEXITCODE -ne 0) {
        throw "$what failed (exit code $LASTEXITCODE)"
    }
    $output
}

# Create a fresh directory on the target for this run.
function New-RemoteDirectory {
    $dir = (Invoke-Checked "Creating the temporary directory" { ssh.exe $Target "mktemp -d /tmp/mon-runner-setup.XXXXXXXX" }) |
        Select-Object -Last 1
    $dir = "$dir".Trim()
    if ($dir -notmatch '^/tmp/mon-runner-setup\.[A-Za-z0-9]{8}$') {
        throw "Unexpected directory on the target host '$dir'"
    }
    $dir
}

# Copy the files into a fresh directory and run install.sh there with sudo.
# Remove only that directory, even on failure.
function Invoke-RemoteSetup([string[]]$files, [string]$arguments) {
    $dir = New-RemoteDirectory
    try {
        foreach ($file in $files) {
            Invoke-Checked "Copying $(Split-Path -Leaf $file)" { scp.exe -q $file "${Target}:$dir/" } | Out-Null
        }
        # Allocate a terminal so sudo can prompt for a password.
        ssh.exe -t $Target "sudo sh $dir/install.sh $arguments"
        if ($LASTEXITCODE -ne 0) {
            throw "Setup on $Target failed (exit code $LASTEXITCODE)"
        }
    }
    finally {
        ssh.exe $Target "rm -r -- '$dir'"
    }
}

# Read the invitation only from the clipboard. Start the script before copying the
# invitation so copying the command itself cannot overwrite the invitation.
function Read-Invitation {
    $pattern = '^mon-invite-1:(\d{1,5}):([0-9a-f]{64}):([0-9a-f]{64})$'
    $read = { "$(Get-Clipboard -Raw)" -replace '\s', '' }
    $text = & $read
    if ($text -notmatch $pattern) {
        Write-Host "In Settings → Extensions → Remote computers, select 'Add computer…' and then 'Copy'."
        Write-Host "Waiting up to 3 minutes for the invitation on the clipboard. Press Ctrl+C to cancel."
        $until = (Get-Date).AddMinutes(3)
        while ((Get-Date) -lt $until -and $text -notmatch $pattern) {
            Start-Sleep -Milliseconds 500
            $text = & $read
        }
    }
    if ($text -notmatch $pattern) {
        throw "No invitation found on the clipboard. Run the script again, then select 'Copy' in the app."
    }
    # Clear the invitation from the clipboard as soon as possible.
    Set-Clipboard -Value " "
    Write-Host "Invitation received. Clipboard cleared."
    [pscustomobject]@{ Port = [int]$Matches[1]; Pin = $Matches[2]; Token = $Matches[3] }
}

switch ($Action) {
    "Pair" {
        $invitation = Read-Invitation
        $address = $HubAddress
        if (-not $address) {
            # The first field of SSH_CLIENT gives our address as seen by the target.
            $client = (Invoke-Checked "Looking up the hub address" { ssh.exe $Target 'echo $SSH_CLIENT' }) | Select-Object -Last 1
            $address = ("$client".Trim() -split ' ')[0]
        }
        $ip = $null
        if (-not [System.Net.IPAddress]::TryParse($address, [ref]$ip)) {
            throw "Invalid IP address '$address'"
        }
        $hub = if ($ip.AddressFamily -eq 'InterNetworkV6') { "[$address]:$($invitation.Port)" } else { "${address}:$($invitation.Port)" }
        Write-Host "The runner will connect to $hub."
        $dir = New-RemoteDirectory
        try {
            # Use stdin to write a private file, then install it for the service with sudo.
            "hub=$hub`npin=$($invitation.Pin)`ntoken=$($invitation.Token)`n" |
                ssh.exe $Target "umask 077 && cat > '$dir/invitation.txt'"
            if ($LASTEXITCODE -ne 0) {
                throw "Invitation transfer failed (exit code $LASTEXITCODE)"
            }
            ssh.exe -t $Target "sudo sh -c 'install -d -o mon-runner -g mon-runner -m 0700 /var/lib/mon-runner/uplink && install -o mon-runner -g mon-runner -m 0600 $dir/invitation.txt /var/lib/mon-runner/uplink/invitation.txt'"
            if ($LASTEXITCODE -ne 0) {
                throw "Could not save the invitation (exit code $LASTEXITCODE)"
            }
        }
        finally {
            ssh.exe $Target "rm -r -- '$dir'"
        }
        Write-Host "Invitation sent. Wait a few seconds, then run this command to check the runner key."
        Write-Host "  ssh $Target journalctl -u mon-runner.service -g key -n 3"
        Write-Host "In Settings → Extensions, approve the computer only if the keys match."
    }
    "Status" {
        Invoke-Checked "Status" {
            ssh.exe $Target "systemctl --no-pager status mon-runner.service; journalctl --no-pager -u mon-runner.service -n 10"
        }
    }
    "Remove" {
        Invoke-RemoteSetup @((Join-Path $packaging "install.sh")) ("remove" + $(if ($Purge) { " --purge" } else { "" }))
    }
    "Install" {
        $linuxRepo = (Invoke-Checked "WSL path" { wsl.exe -d $Distro -- wslpath -a ($repo -replace '\\', '/') }).Trim()
        $targetDir = '$HOME/monitor-target'
        if (-not $NoBuild) {
            Write-Host "Building mon-runner in WSL ($Distro) ..."
            Invoke-Checked "Build" {
                wsl.exe -d $Distro --cd $linuxRepo -- bash -lc "CARGO_TARGET_DIR=$targetDir ~/.cargo/bin/cargo build --release --locked -p mon-runner"
            } | Out-Host
        }
        $binary = (Invoke-Checked "Build path" { wsl.exe -d $Distro -- bash -lc "wslpath -w $targetDir/release/mon-runner" }).Trim()
        if (-not (Test-Path $binary)) {
            throw "Build not found at $binary"
        }
        Write-Host "Setting up the service with sudo on $Target ..."
        $files = @($binary, (Join-Path $packaging "install.sh"), (Join-Path $packaging "mon-runner.service"))
        Invoke-RemoteSetup $files ("install" + $(if ($AdoptAccount) { " --adopt-account" } else { "" }))
    }
}

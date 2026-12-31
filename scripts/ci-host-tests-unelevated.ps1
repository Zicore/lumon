<#
.SYNOPSIS
    Runs the extension host process tests and the integration tests of the remote and agents extensions
    under a dedicated standard account.

.NOTES
    GitHub's Windows runner runs as administrator, so the host refuses to start
    extensions. There, cargo xtask check only tests that refusal. This script then
    tests the job object, process lifetime and protocol with real processes.
    It needs administrator privileges to create and remove a local account.
#>
$ErrorActionPreference = 'Stop'

$workspace = Split-Path -Parent $PSScriptRoot
# Each package and test target pair launches real extensions.
$tests = @(@('mon-plugin', 'host'), @('mon-remote-plugin', 'chain'), @('mon-agents-plugin', 'chain'))
$programs = foreach ($test in $tests) {
    $package, $name = $test
    $artifacts = cargo test --manifest-path (Join-Path $workspace 'Cargo.toml') -p $package --test $name --no-run --message-format=json
    if ($LASTEXITCODE -ne 0) { throw "Failed to build $package/$name" }
    $exe = $artifacts | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq $name -and $_.executable } |
        Select-Object -Last 1 -ExpandProperty executable
    if (-not $exe) { throw "Test executable for $package/$name not found" }
    $exe
}

$user = 'mon-ci-tests'
$bytes = [Security.Cryptography.RandomNumberGenerator]::GetBytes(24)
$password = [Convert]::ToBase64String($bytes) + 'a1!'
$computer = [ADSI]"WinNT://$env:COMPUTERNAME,computer"
$account = $computer.Create('User', $user)
$account.SetPassword($password)
$account.SetInfo()
try {
    # Look up the Users group by SID so this works in any language.
    $users = (New-Object Security.Principal.SecurityIdentifier 'S-1-5-32-545').Translate([Security.Principal.NTAccount]).Value.Split('\')[-1]
    try { ([ADSI]"WinNT://$env:COMPUTERNAME/$users,group").Add("WinNT://$env:COMPUTERNAME/$user,user") } catch {}

    # Grant read access to the build directory (test binary and demo extension).
    $target = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $programs[0]))
    icacls $target /grant "${user}:(OI)(CI)RX" /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Could not grant read access to $target" }
    $temp = Join-Path ([IO.Path]::GetTempPath()) 'mon-unelevated'
    New-Item -ItemType Directory -Force $temp | Out-Null
    icacls $temp /grant "${user}:(OI)(CI)M" /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Could not grant write access to $temp" }
    $env:TEMP = $temp
    $env:TMP = $temp
    # Fail each test if the process still has elevated privileges.
    $env:MON_TEST_UNELEVATED = '1'

    $credential = New-Object Management.Automation.PSCredential(
        "$env:COMPUTERNAME\$user", (ConvertTo-SecureString $password -AsPlainText -Force))
    foreach ($exe in $programs) {
        $out = Join-Path $temp 'stdout.txt'
        $err = Join-Path $temp 'stderr.txt'
        $process = Start-Process -FilePath $exe -ArgumentList '--test-threads=4' -Credential $credential `
            -WorkingDirectory $temp -RedirectStandardOutput $out -RedirectStandardError $err -Wait -PassThru
        $stdout = Get-Content -Raw $out
        $stderr = Get-Content -Raw $err
        Write-Output "== $(Split-Path -Leaf $exe)" $stdout $stderr
        if ($process.ExitCode -ne 0) { throw "$exe failed under the standard account ($($process.ExitCode))" }
        # Elevation must never cause a test to be skipped here.
        if ($stderr -match 'Test entfällt') { throw "$exe ran with elevated privileges" }
        if ($stdout -notmatch 'test result: ok\. [1-9]\d* passed; 0 failed') { throw "Incomplete test results for $exe" }
    }
} finally {
    $computer.Delete('User', $user)
}

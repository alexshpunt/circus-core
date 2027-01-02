param([Parameter(Mandatory=$true)][string]$Source)
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ('hc-fork-test-' + [Guid]::NewGuid().ToString('N'))
$installer = Join-Path $PSScriptRoot '..\distribution\fork-install.ps1'
$oldInstall = $env:HC_INSTALL_DIR
$oldPath = $env:PATH
$oldBase = $env:HC_FORK_RELEASE_BASE
$oldSession = $env:HC_SESSION
$oldState = $env:XDG_STATE_HOME
$oldConfig = $env:XDG_CONFIG_HOME
$oldSocket = $env:HC_SOCKET
$oldMarker = $env:HC_INSTALLER_ENV_PROBE
$started = $false
try {
    $assets = Join-Path $root 'assets'
    $stage = Join-Path $root 'stage'
    $dir = Join-Path $root 'install'
    New-Item -ItemType Directory -Force $assets, $stage, $dir | Out-Null
    Copy-Item (Join-Path $source 'herdr-core.exe') (Join-Path $stage 'circus-core.exe')
    Copy-Item -Recurse (Join-Path $source 'conpty') $stage
    $zip = Join-Path $assets 'circus-core-windows-x86_64.zip'
    Compress-Archive -Path "$stage\*" -DestinationPath $zip
    $sum = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
    $checksum = "$zip.sha256"
    [IO.File]::WriteAllText($checksum, ('0' * 64) + "`n")
    $env:HC_INSTALL_DIR = $dir
    $env:HC_FORK_RELEASE_BASE = ([Uri]::new($assets)).AbsoluteUri.TrimEnd('/')
    $old = Join-Path $dir 'herdr-core.exe'
    Copy-Item (Join-Path $source 'herdr-core.exe') $old
    Copy-Item -Recurse (Join-Path $source 'conpty') $dir
    $before = (Get-FileHash $old).Hash
    $rejected = $false
    try { & $installer } catch { $rejected = $true }
    if (-not $rejected -or (Get-FileHash $old).Hash -ne $before) { throw 'checksum mismatch did not preserve the existing binary' }
    [IO.File]::WriteAllText($checksum, $sum + "`n")
    [IO.File]::SetLastWriteTimeUtc($old, [DateTime]::UtcNow.AddDays(-10))
    $stamp = [IO.File]::GetLastWriteTimeUtc($old)
    & $installer
    if ([IO.File]::GetLastWriteTimeUtc($old) -ne $stamp) { throw 'unchanged binary was replaced' }
    # Herdr Core uses the same file. It stays, and Circus Core comes beside it.
    Remove-Item $old, (Join-Path $dir 'circus.exe') -ErrorAction SilentlyContinue
    $theirs = Join-Path $env:SystemRoot 'System32\whoami.exe'
    Copy-Item $theirs $old
    $own = Join-Path $dir 'circus-core.exe'
    # Another circus in PATH does not take the name from a folder that the user chose.
    $other = Join-Path $root 'other'
    New-Item -ItemType Directory -Force $other | Out-Null
    [IO.File]::WriteAllText((Join-Path $other 'circus.cmd'), '@exit /b 0')
    $env:PATH = "$other;$oldPath"
    & $installer
    $env:PATH = $oldPath
    if ((Get-FileHash $old).Hash -ne (Get-FileHash $theirs).Hash) { throw 'the installer replaced a program that is not Circus Core' }
    Remove-Item $old
    $old = $own
    if ((Get-FileHash $old).Hash -ne $before) { throw 'fresh installation does not contain the verified binary' }
    if ((Get-FileHash (Join-Path $dir 'circus.exe')).Hash -ne $before) { throw 'fresh installation has no circus.exe' }

    # A changed binary must use the planned update path and keep a real terminal alive.
    $env:HC_SESSION = 'forktest-' + [Guid]::NewGuid().ToString('N')
    $env:XDG_STATE_HOME = Join-Path $root 'state'
    $env:XDG_CONFIG_HOME = Join-Path $root 'config'
    $env:HC_SOCKET = $null
    $conpty = Join-Path $dir 'conpty\conpty.dll'
    $conptyHash = (Get-FileHash (Join-Path $stage 'conpty\conpty.dll')).Hash
    [IO.File]::AppendAllText($conpty, 'test marker')
    & $old server start | Out-Null
    if ($LASTEXITCODE) { throw 'isolated core did not start' }
    $started = $true
    $terminal = (& $old --json run --bg -- powershell.exe -NoProfile -Command 'Start-Sleep 30' | ConvertFrom-Json).address
    if ($LASTEXITCODE -or -not $terminal) { throw 'isolated terminal did not start' }
    & $installer
    $live = (& $old --json get $terminal | ConvertFrom-Json).state
    if ($LASTEXITCODE -or $live -ne 'live') { throw 'updating did not preserve the terminal' }
    if ((Get-FileHash $old).Hash -ne $before) { throw 'update did not install the verified binary' }
    if ((Get-FileHash $conpty).Hash -ne $conptyHash) { throw 'update did not install the verified ConPTY' }

    # An update with no running core must not start one with the installer's agent environment.
    & $old server stop | Out-Null
    if ($LASTEXITCODE) { throw 'isolated core did not stop' }
    $env:HC_INSTALLER_ENV_PROBE = 'agent-only'
    [IO.File]::AppendAllText($conpty, 'test marker')
    & $installer
    if ($env:HC_INSTALLER_ENV_PROBE -ne 'agent-only') { throw 'installer changed caller environment' }
    $probe = Join-Path $root 'environment.txt'
    $script = Join-Path $root 'environment.ps1'
    [IO.File]::WriteAllText($script, "[IO.File]::WriteAllText('$probe', [string]`$env:HC_INSTALLER_ENV_PROBE)")
    & $old --json run --bg -- powershell.exe -NoProfile -File $script | Out-Null
    if ($LASTEXITCODE) { throw 'environment probe did not start' }
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while (-not (Test-Path $probe) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
    if (-not (Test-Path $probe)) { throw 'environment probe did not finish' }
    if ([IO.File]::ReadAllText($probe) -ne '') { throw 'core inherited installer agent environment' }

    # The last release updates to this build. Its terminal goes on, and the command is circus, whatever it was before.
    & $old server stop | Out-Null
    if ($LASTEXITCODE) { throw 'isolated core did not stop' }
    $started = $false
    $env:HC_INSTALL_DIR = $dir = Join-Path $root 'released'
    $env:HC_SESSION = 'forktest-' + [Guid]::NewGuid().ToString('N')
    $env:HC_FORK_RELEASE_BASE = $null
    & $installer
    # The installers before the name circus-core put the program into this file.
    $old = Join-Path $dir 'herdr-core.exe'
    Rename-Item (Join-Path $dir 'circus-core.exe') 'herdr-core.exe'
    # This installer makes circus.exe. The one of the release made the link with the name that its core had.
    Remove-Item (Join-Path $dir 'circus.exe')
    $former = Join-Path $dir 'hc.exe' # fork-rename: keep
    New-Item -ItemType HardLink -Path $former -Target $old | Out-Null
    & $old server start | Out-Null
    if ($LASTEXITCODE) { throw 'released core did not start' }
    $started = $true
    $version = & $old --version
    $terminal = (& $old --json run --bg -- cmd.exe /d /k | ConvertFrom-Json).address
    if ($LASTEXITCODE -or -not $terminal) { throw 'terminal of the released core did not start' }
    $env:HC_FORK_RELEASE_BASE = ([Uri]::new($assets)).AbsoluteUri.TrimEnd('/')
    & $installer
    if ((Get-FileHash $old).Hash -ne $before) { throw 'the released core did not update' }
    & $old send $terminal 'echo still-%COMSPEC%' | Out-Null
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while (-not ((& $old read $terminal | Out-String) -match 'still-C:') -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 100 }
    if (-not ((& $old read $terminal | Out-String) -match 'still-C:')) { throw 'the update stopped the terminal of the released core' }
    if (Test-Path $former) { throw 'the former command is still there' }
    $command = Join-Path $dir 'circus.exe'
    if (-not (Test-Path $command) -or (Get-FileHash $command).Hash -ne $before) { throw 'the update made no circus.exe' }
    & $command server status | Out-Null
    if ($LASTEXITCODE) { throw 'circus does not reach the core' }
    Write-Host "$version updated to $(& $command --version)."
} finally {
    $env:HC_INSTALL_DIR = $oldInstall
    if ($started) { & $old server stop | Out-Null }
    $env:HC_SESSION = $oldSession
    $env:XDG_STATE_HOME = $oldState
    $env:XDG_CONFIG_HOME = $oldConfig
    $env:HC_SOCKET = $oldSocket
    $env:HC_INSTALLER_ENV_PROBE = $oldMarker
    $env:HC_FORK_RELEASE_BASE = $oldBase
    $env:PATH = $oldPath
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

# Installs the personal fork's latest Windows build. Running terminals survive updates.
# HC_INSTALL_DIR selects another destination. HC_FORK_RELEASE_BASE selects an
# already pinned release URL, for a mirror or an isolated installer test.
& {
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
function Fail($why) { throw "circus: $why" }
function Hash($path) {
    $stream = [IO.File]::OpenRead($path)
    try { -join ([Security.Cryptography.SHA256]::Create().ComputeHash($stream) | ForEach-Object { $_.ToString('x2') }) }
    finally { $stream.Close() }
}

# Herdr Core and the former Circus Core have the same file. Only Circus Core answers the question or has a version of the fork.
function Test-CircusCore($program) {
    if (-not (Test-Path $program)) { return $false }
    try {
        $ErrorActionPreference = 'Continue'
        if ("$(& $program __is-circus-core 2>$null)" -eq 'circus-core') { return $true }
        return "$(& $program --version 2>$null)" -match '-fork\.'
    } catch { return $false } finally { $ErrorActionPreference = 'Stop' }
}
# A core that is there already keeps its folder. It moves to the new one itself, when none of its terminals runs.
function Find-Core($folder) {
    if ($env:HC_INSTALL_DIR) { $former = $folder } else { $former = Join-Path $env:LOCALAPPDATA 'Programs\herdr-core' }
    $own = Join-Path $folder 'circus-core.exe'
    $old = Join-Path $former 'herdr-core.exe'
    if (-not (Test-Path $own) -and (Test-CircusCore $old)) { return $old }
    return $own
}

# A missing core can be started by update. Give it the login environment,
# not variables injected into the installer by the current agent.
function Invoke-ForkCoreUpdate($existing, $new) {
    $start = [Diagnostics.ProcessStartInfo]::new()
    if ($env:SSH_CONNECTION -or $env:SSH_CLIENT -or $env:SSH_TTY) {
        try {
            $ErrorActionPreference = 'Continue'
            & $new __supports-interactive-update 2>$null
            $supportsInteractiveUpdate = $LASTEXITCODE -eq 0
        } finally { $ErrorActionPreference = 'Stop' }
        if (-not $supportsInteractiveUpdate) { Fail 'this release cannot safely update a Windows core over SSH; update from the desktop instead' }
        $start.FileName = $new
        $start.Arguments = '__update-installed "' + $existing + '" "' + $new + '"'
    } else {
        $start.FileName = $existing
        $start.Arguments = 'update --from "' + $new + '"'
    }
    $start.UseShellExecute = $false
    $child = $start.EnvironmentVariables
    $child.Clear()
    $machine = [Environment]::GetEnvironmentVariables('Machine')
    $user = [Environment]::GetEnvironmentVariables('User')
    foreach ($variables in @($machine, $user)) {
        foreach ($key in $variables.Keys) {
            if ($key -ine 'Path') { $child[$key] = [Environment]::ExpandEnvironmentVariables([string]$variables[$key]) }
        }
    }
    $child['Path'] = [Environment]::ExpandEnvironmentVariables(([string]$machine['Path'] + ';' + [string]$user['Path']))
    # These describe the current Windows login or explicitly select an isolated core.
    foreach ($key in @('SystemRoot', 'WINDIR', 'COMSPEC', 'TEMP', 'TMP', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'HOMEDRIVE', 'HOMEPATH', 'USERNAME', 'USERDOMAIN', 'COMPUTERNAME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_STATE_HOME', 'XDG_RUNTIME_DIR', 'HC_SESSION', 'HC_SOCKET', 'SSH_CONNECTION', 'SSH_CLIENT', 'SSH_TTY')) {
        $value = [Environment]::GetEnvironmentVariable($key, 'Process')
        if ($null -ne $value) { $child[$key] = $value }
    }
    $process = [Diagnostics.Process]::Start($start)
    try {
        $process.WaitForExit()
        if ($process.ExitCode -ne 0) { Fail "updating $existing failed" }
    } finally { $process.Dispose() }
}
$dir = if ($env:HC_INSTALL_DIR) { $env:HC_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\circus-core' }
$exe = Find-Core $dir
$dir = Split-Path $exe
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
if ($arch -ne 'AMD64') { Fail "no Windows build for $arch" }
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
if (-not (Get-Command curl.exe -ErrorAction SilentlyContinue) -or -not (Test-Path $tar)) { Fail 'needs curl.exe and Windows tar.exe' }

if ($env:HC_FORK_RELEASE_BASE) {
    $base = $env:HC_FORK_RELEASE_BASE.TrimEnd('/')
} else {
    # The page and not the API of GitHub: the API allows 60 requests in an hour for all computers behind one address.
    $latest = curl.exe -fsS -o NUL -w '%{redirect_url}' 'https://github.com/alexshpunt/circus-core/releases/latest'
    if ($LASTEXITCODE) { Fail 'cannot reach github.com' }
    if ($latest -notmatch '/tag/(fork-[0-9]+-[0-9]+)$') { Fail 'latest release is not a fork build' }
    $tag = $Matches[1]
    # Pin both downloads to one release, even if latest changes between requests.
    $base = "https://github.com/alexshpunt/circus-core/releases/download/$tag"
}
$tmp = Join-Path ([IO.Path]::GetTempPath()) ('hc-fork-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
    $name = 'circus-core-windows-x86_64.zip'
    curl.exe -fsSL "$base/$name.sha256" -o "$tmp\sha256"
    # A release from before this name has only the former one.
    if ($LASTEXITCODE) {
        $name = 'herdr-core-windows-x86_64.zip'
        curl.exe -fsSL "$base/$name.sha256" -o "$tmp\sha256"
    }
    if ($LASTEXITCODE) { Fail 'cannot download checksum' }
    $want = (([IO.File]::ReadAllText("$tmp\sha256")) -split '\s+')[0].ToLowerInvariant()
    if ($want -notmatch '^[0-9a-f]{64}$') { Fail 'invalid checksum' }
    curl.exe -fsSL "$base/$name" -o "$tmp\circus.zip"
    if ($LASTEXITCODE) { Fail 'cannot download core' }
    if ((Hash "$tmp\circus.zip") -ne $want) { Fail 'checksum mismatch' }
    New-Item -ItemType Directory -Force "$tmp\circus" | Out-Null
    & $tar -xf "$tmp\circus.zip" -C "$tmp\circus"
    # An update by a core from before the command circus takes only a program with the former file name.
    $new = "$tmp\circus\herdr-core.exe"
    if (Test-Path "$tmp\circus\circus-core.exe") { Rename-Item "$tmp\circus\circus-core.exe" 'herdr-core.exe' }
    if ($LASTEXITCODE -or -not (Test-Path $new) -or -not (Test-Path "$tmp\circus\conpty\conpty.dll") -or -not (Test-Path "$tmp\circus\conpty\x64\OpenConsole.exe")) { Fail 'the archive is incomplete' }
    & $new --version | Out-Null
    if ($LASTEXITCODE) { Fail 'the downloaded core does not run' }
    New-Item -ItemType Directory -Force $dir | Out-Null
    $same = (Test-Path $exe) -and (Hash $exe) -eq (Hash $new)
    if ($same) {
        foreach ($file in @('conpty\conpty.dll', 'conpty\x64\OpenConsole.exe')) {
            $installed = Join-Path $dir $file
            $incoming = Join-Path "$tmp\circus" $file
            if (-not (Test-Path $installed) -or (Hash $installed) -ne (Hash $incoming)) { $same = $false; break }
        }
    }
    if ($same) {
        Write-Host 'The fork core is already installed.'
    } elseif (Test-Path $exe) {
        Invoke-ForkCoreUpdate $exe $new
    } else {
        New-Item -ItemType Directory -Force (Join-Path $dir 'conpty\x64') | Out-Null
        Copy-Item -Force $new $exe
        Copy-Item -Force "$tmp\circus\conpty\conpty.dll" (Join-Path $dir 'conpty\conpty.dll')
        Copy-Item -Force "$tmp\circus\conpty\x64\OpenConsole.exe" (Join-Path $dir 'conpty\x64\OpenConsole.exe')
        Write-Host "Fork core installed into $dir."
    }
    # The update can have moved the core to its own folder.
    if (-not (Test-Path $exe)) {
        $exe = Find-Core (Join-Path $env:LOCALAPPDATA 'Programs\circus-core')
        $dir = Split-Path $exe
    }
    Copy-Item -Recurse -Force "$tmp\circus\THIRD-PARTY-NOTICES" $dir -ErrorAction SilentlyContinue
    # A folder of the user's choice is not added to PATH, so its circus cannot hide another one.
    $isFree = $env:HC_INSTALL_DIR -or -not (Get-Command circus -ErrorAction SilentlyContinue)
    if ($isFree -and -not (Test-Path (Join-Path $dir 'circus.exe'))) {
        New-Item -ItemType HardLink -Path (Join-Path $dir 'circus.exe') -Target $exe | Out-Null
    }
    if (-not $env:HC_INSTALL_DIR) {
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
        try {
            $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $listed = $raw -split ';' | Where-Object { $_.Trim().TrimEnd('\') -ieq $dir.TrimEnd('\') }
            if (-not $listed) {
                $kind = if ($key.GetValueNames() -contains 'Path') { $key.GetValueKind('Path') } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
                $key.SetValue('Path', $(if ($raw) { "$($raw.TrimEnd(';'));$dir" } else { $dir }), $kind)
                [Environment]::SetEnvironmentVariable('HC_INSTALLING', '1', 'User')
                [Environment]::SetEnvironmentVariable('HC_INSTALLING', $null, 'User')
            }
        } finally { $key.Close() }
    }
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
}

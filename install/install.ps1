# hdcut installer for Windows (Windows PowerShell 5.1 and PowerShell 7).
#
#   irm https://pcro.land/hdcut.ps1 | iex
#
# Downloads the latest hdcut release from GitHub (and verifies its SHA-256
# when GitHub lists one) and installs it. ffmpeg and ffprobe are not
# installed: download them later in the app (Tools > Tools setup) or with
# "hdcut --get-tools". Run it again to update an existing install.
# While it works it shows "Installing hdcut X..." with cycling dots (only on a
# real console; redirected output gets the line once).
#
# Installs into %LOCALAPPDATA%\Programs\hdcut, adds that folder to the user
# PATH (the machine PATH is never touched), creates a Start menu and a desktop shortcut
# and associates .hdcut project files with hdcut (per user, in HKCU\Software\Classes).
# config.toml and the tools already there are never removed.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # the progress bar makes downloads very slow in 5.1
try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch { }

$Repo = 'pcrlnd/hdcut'
$Api = "https://api.github.com/repos/$Repo/releases/latest"
$Asset = 'hdcut.exe'
$Download = "https://github.com/$Repo/releases/latest/download/$Asset"

function Format-PathEntry([string]$Entry) {
    # expand %VARS%, trim spaces, quotes and trailing backslashes
    $e = [Environment]::ExpandEnvironmentVariables($Entry.Trim()).Trim('"')
    return $e.TrimEnd('\')
}

# Returns the new PATH string with $InstallDir added, or $null when it is
# already there (case-insensitive, trailing backslashes ignored).
function Get-PathWithDir([string]$CurrentPath, [string]$InstallDir) {
    $want = Format-PathEntry $InstallDir
    $entries = @()
    if ($CurrentPath) { $entries = @($CurrentPath.Split(';') | Where-Object { $_.Trim() -ne '' }) }
    foreach ($e in $entries) {
        if ((Format-PathEntry $e) -ieq $want) { return $null }
    }
    $base = ''
    if ($CurrentPath) { $base = $CurrentPath.TrimEnd(';') }
    if ($base) { return $base + ';' + $InstallDir.TrimEnd('\') }
    return $InstallDir.TrimEnd('\')
}

# Adds $InstallDir to the PATH value stored under the registry key $KeyPath
# (the user environment key). Reads the raw value so %VAR% entries stay
# unexpanded, and keeps REG_EXPAND_SZ. Returns $true when it changed it.
function Add-DirToRegistryPath([string]$KeyPath, [string]$InstallDir) {
    $raw = ''
    $kind = $null
    if (Test-Path -LiteralPath $KeyPath) {
        $key = Get-Item -LiteralPath $KeyPath
        $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        try { $kind = $key.GetValueKind('Path') } catch { $kind = $null }
    } else {
        New-Item -Path $KeyPath -Force | Out-Null
    }
    $new = Get-PathWithDir $raw $InstallDir
    if ($null -eq $new) { return $false }
    $type = 'ExpandString'
    if ($kind -eq [Microsoft.Win32.RegistryValueKind]::String -and $new -notmatch '%') { $type = 'String' }
    Set-ItemProperty -LiteralPath $KeyPath -Name 'Path' -Value $new -Type $type
    return $true
}

# Tells running programs (Explorer) that the environment changed. Each call
# sends WM_SETTINGCHANGE.
function Send-EnvironmentChange {
    [Environment]::SetEnvironmentVariable('HDCUT_INSTALL_REFRESH', '1', 'User')
    [Environment]::SetEnvironmentVariable('HDCUT_INSTALL_REFRESH', $null, 'User')
}

function New-HdcutShortcut([string]$LinkPath, [string]$Target, [string]$WorkDir) {
    $sh = New-Object -ComObject WScript.Shell
    $lnk = $sh.CreateShortcut($LinkPath)
    $lnk.TargetPath = $Target
    $lnk.WorkingDirectory = $WorkDir
    $lnk.Description = 'Cut recordings frame-accurately and remove commercials'
    $lnk.Save()
}

# Associates .hdcut project files with $Exe for the current user (HKCU only, no
# admin). A choice the user made in Explorer (FileExts\.hdcut\UserChoice) is not touched.
function Register-HdcutFileType([string]$Exe) {
    $classes = 'HKCU:\Software\Classes'
    $set = {
        param([string]$Path, [string]$Value)
        if (-not (Test-Path -LiteralPath $Path)) { New-Item -Path $Path -Force | Out-Null }
        Set-ItemProperty -LiteralPath $Path -Name '(default)' -Value $Value
    }
    & $set "$classes\.hdcut" 'hdcut.project'
    & $set "$classes\hdcut.project" 'hdcut project'
    & $set "$classes\hdcut.project\DefaultIcon" ('"' + $Exe + '",0')
    & $set "$classes\hdcut.project\shell\open\command" ('"' + $Exe + '" "%1"')
}

# Tells Explorer that file associations changed (SHCNE_ASSOCCHANGED).
function Send-AssocChange {
    if (-not ('HdcutShell' -as [type])) {
        Add-Type -Namespace '' -Name 'HdcutShell' -MemberDefinition '[System.Runtime.InteropServices.DllImport("shell32.dll")] public static extern void SHChangeNotify(int wEventId, uint uFlags, System.IntPtr dwItem1, System.IntPtr dwItem2);'
    }
    [HdcutShell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
}

# hdcut logo rendered to ANSI, base64 of the UTF-8 bytes; generated, regenerate if
# the logo changes. Printed only with color and only on the ANSI path.
$script:LogoB64 = 'CiAbWzM4OzU7MTk2beKWiOKWiCAgG1swbSAgICAgICAgG1szODs1OzIxNG3ilojilogbWzBtICAgICAgICAgICAgICAgICAbWzM4OzU7ODJtIOKWiOKWiBtbMG0gIBtbMG0KIBtbMzg7NTsxOTZt4paI4paI4paE4paEG1swbRtbMzg7NTsxOTZt4paEIBtbMG0gIBtbMzg7NTsyMDJtIOKWhOKWhOKWhBtbMG0bWzM4OzU7MjE0beKWiOKWiBtbMG0gIBtbMzg7NTsyMjBt4paE4paE4paEG1swbRtbMzg7NTsyMjZt4paE4paEG1swbSAgG1szODs1OzE5MG3iloTiloQgIBtbMG0bWzM4OzU7MTE4beKWhOKWhBtbMG0gIBtbMzg7NTs4Mm3iloTilojilogbWzBtG1szODs1OzQ2beKWhOKWhBtbMG0bWzBtCiAbWzM4OzU7MTk2beKWiOKWiCAgG1swbRtbMzg7NTsxOTZt4paI4paIG1swbSAgG1szODs1OzIwMm3ilojiloggIBtbMG0bWzM4OzU7MjE0beKWiOKWiBtbMG0gIBtbMzg7NTsyMjBt4paI4paIIBtbMG0gICAgG1szODs1OzE5MG3ilojiloggIBtbMG0bWzM4OzU7MTE4beKWiOKWiBtbMG0gIBtbMzg7NTs4Mm0g4paI4paIG1swbSAgG1swbQogG1szODs1OzE5Nm3ilojiloggIBtbMG0bWzM4OzU7MTk2beKWiOKWiBtbMG0gIBtbMzg7NTsyMDJt4paA4paI4paE4paEG1swbRtbMzg7NTsyMTRt4paI4paIG1swbSAgG1szODs1OzIyMG3iloDilojiloQbWzBtG1szODs1OzIyNm3iloTiloQbWzBtICAbWzM4OzU7MTkwbeKWgOKWiOKWhOKWhBtbMG0bWzM4OzU7MTE4beKWiOKWiBtbMG0gIBtbMzg7NTs4Mm0g4paA4paIG1swbRtbMzg7NTs0Nm3iloTiloQbWzBtG1swbQoKIBtbMzg7NTszM23ilojiloDilojiloDilojiloDilojiloDilogbWzBtICAbWzM4OzU7MjU1beKUghtbMG0gICAgICAgICAgICAgG1szODs1OzI1NW3ilIIbWzBtICAbWzM4OzU7NDZt4paI4paA4paI4paA4paI4paA4paI4paA4paIG1swbQogG1szODs1OzMzbeKWiOKWhOKWiOKWhOKWiOKWhOKWiOKWhOKWiBtbMG0gIBtbMzg7NTsyNTVt4pSCG1swbSAgG1szODs1OzE5Nm3ilojiloDilojiloDilojiloDilojiloDilogbWzBtICAbWzM4OzU7MjU1beKUghtbMG0gIBtbMzg7NTs0Nm3ilojiloTilojiloTilojiloTilojiloTilogbWzBtCiAgICAgICAgICAgIBtbMzg7NTsyNTVt4pSCG1swbSAgG1szODs1OzE5Nm3ilojiloTilojiloTilojiloTilojiloTilogbWzBtICAbWzM4OzU7MjU1beKUghtbMG0gIBtbMG0bWzBtCg=='

# ---- colors: same palette as deew (none with NO_COLOR or redirected output) --
# bold cyan = hdcut, bold yellow = paths, yellow = warnings, gray = details,
# white on red = ERROR.
$script:Esc = [string][char]27
$script:UseColor = $false
$script:UseAnsi = $false
try {
    if (-not [Environment]::GetEnvironmentVariable('NO_COLOR') -and -not [Console]::IsOutputRedirected) {
        $script:UseColor = $true
        if ($PSVersionTable.PSVersion.Major -ge 6 -or $Host.UI.SupportsVirtualTerminal) { $script:UseAnsi = $true }
    }
} catch { }

# Segments are @(text, style) pairs; styles: plain, bold-cyan, bold-yellow,
# yellow, gray, error.
function Get-Ansi([string]$Style) {
    $e = $script:Esc
    switch ($Style) {
        'bold-cyan'   { return "$e[1;36m" }
        'yellow'      { return "$e[33m" }
        'bold-yellow' { return "$e[1;33m" }
        'gray'        { return "$e[38;5;240m" }
        'error'       { return "$e[38;5;231;41m" }
        default       { return '' }
    }
}

function Write-Segments($Segments, [switch]$NoNewline) {
    foreach ($seg in $Segments) {
        $text = [string]$seg[0]
        $style = [string]$seg[1]
        if ($text -eq '') { continue }
        if (-not $script:UseColor -or $style -eq 'plain') {
            Write-Host $text -NoNewline
        } elseif ($script:UseAnsi) {
            Write-Host ((Get-Ansi $style) + $text + $script:Esc + '[0m') -NoNewline
        } else {
            switch ($style) {
                'bold-cyan'   { Write-Host $text -NoNewline -ForegroundColor Cyan }
                'yellow'      { Write-Host $text -NoNewline -ForegroundColor Yellow }
                'bold-yellow' { Write-Host $text -NoNewline -ForegroundColor Yellow }
                'gray'        { Write-Host $text -NoNewline -ForegroundColor DarkGray }
                'error'       { Write-Host $text -NoNewline -ForegroundColor White -BackgroundColor DarkRed }
                default       { Write-Host $text -NoNewline }
            }
        }
    }
    if (-not $NoNewline) { Write-Host '' }
}

function Write-Warn([string]$Text) {
    Write-Segments @(@('Warning:', 'yellow'), @(" $Text", 'plain'))
}

# "Installing hdcut X..." line with cycling dots. Animated only on a console
# (rewritten with a carriage return); otherwise printed once.
$script:SpinOpen = $false
$script:SpinTag = ''
$script:SpinN = 3
$script:SpinWatch = $null

function Write-Spin([int]$N) {
    $dots = ('.' * $N).PadRight(3)
    Write-Segments @(@("`r", 'plain'), @('Installing ', 'plain'), @($script:SpinTag, 'bold-cyan'), @($dots, 'plain')) -NoNewline
}

function Start-Spin([string]$Tag) {
    $script:SpinTag = $Tag
    if ($script:UseColor) {
        $script:SpinOpen = $true
        $script:SpinN = 1
        $script:SpinWatch = [Diagnostics.Stopwatch]::StartNew()
        Write-Spin 1
    } else {
        Write-Segments @(@('Installing ', 'plain'), @($Tag, 'bold-cyan'), @('...', 'plain'))
    }
}

# advance the dots when enough time has passed
function Step-Spin {
    if (-not $script:SpinOpen) { return }
    if ($script:SpinWatch.ElapsedMilliseconds -lt 330) { return }
    $script:SpinWatch.Restart()
    $script:SpinN = ($script:SpinN % 3) + 1
    Write-Spin $script:SpinN
}

function Stop-Spin {
    if (-not $script:SpinOpen) { return }
    Write-Spin 3
    Write-Host ''
    $script:SpinOpen = $false
}

# Downloads $Url to $File without blocking the dots.
function Get-FileWithSpin([string]$Url, [string]$File) {
    Add-Type -AssemblyName System.Net.Http
    $client = New-Object System.Net.Http.HttpClient
    try {
        $client.Timeout = [TimeSpan]::FromMinutes(30)
        [void]$client.DefaultRequestHeaders.TryAddWithoutValidation('User-Agent', 'hdcut-installer')
        $task = $client.GetByteArrayAsync($Url)
        try {
            while (-not $task.Wait(100)) { Step-Spin }
            $bytes = $task.Result
        } catch {
            $ex = $_.Exception
            while ($ex.InnerException -and ($ex -is [AggregateException] -or $ex -is [System.Management.Automation.MethodInvocationException])) { $ex = $ex.InnerException }
            throw "Download failed: $Url ($($ex.Message))"
        }
        [IO.File]::WriteAllBytes($File, $bytes)
    } finally {
        $client.Dispose()
    }
}

function Write-Logo {
    if (-not ($script:UseColor -and $script:UseAnsi)) { return }
    try {
        $logo = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($script:LogoB64))
        Write-Host $logo.TrimEnd("`n")
        Write-Host ''
    } catch { }
}

function Invoke-Install {
    Write-Logo

    if (-not $env:LOCALAPPDATA) { throw 'LOCALAPPDATA is not set.' }
    $installDir = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'Programs\hdcut'))

    if (-not [Environment]::Is64BitOperatingSystem) { throw 'hdcut needs a 64-bit Windows.' }

    # warnings are collected and printed after the spinner stops
    $warnings = @()

    # ---- release ------------------------------------------------------------
    $tag = ''
    $want = ''
    try {
        $release = Invoke-RestMethod -Uri $Api -Headers @{ 'User-Agent' = 'hdcut-installer' } -UseBasicParsing
        $tag = [string]$release.tag_name
        $a = @($release.assets | Where-Object { $_.name -eq $Asset })[0]
        if ($a -and ([string]$a.digest) -match '^sha256:([0-9a-fA-F]{64})$') { $want = $Matches[1] }
    } catch {
        $warnings += "Could not read the release info from GitHub ($($_.Exception.Message))."
    }
    if ($tag) { Start-Spin "hdcut $tag" } else { Start-Spin 'hdcut' }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('hdcut-install-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    $dest = Join-Path $installDir $Asset
    try {
        # download and verify first, install afterwards
        $file = Join-Path $tmp $Asset
        Get-FileWithSpin $Download $file
        Step-Spin
        if ($want) {
            $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash
            if ($got -ine $want) { throw "SHA-256 mismatch for $Asset (expected $want, got $got); nothing was installed." }
        } else {
            $warnings += 'No SHA-256 to verify the download with (relying on HTTPS only).'
        }
        Step-Spin

        New-Item -ItemType Directory -Path $installDir -Force | Out-Null
        $part = $dest + '.new'
        try {
            Copy-Item -LiteralPath $file -Destination $part -Force
            try {
                Move-Item -LiteralPath $part -Destination $dest -Force
            } catch {
                # a running program can't be overwritten, but it can be renamed
                if (-not (Test-Path -LiteralPath $dest)) { throw }
                $old = $dest + '.old'
                Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
                Move-Item -LiteralPath $dest -Destination $old -Force
                try {
                    Move-Item -LiteralPath $part -Destination $dest -Force
                } catch {
                    Move-Item -LiteralPath $old -Destination $dest -Force -ErrorAction SilentlyContinue
                    throw
                }
            }
        } catch {
            Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
            throw "Could not write $dest. Is hdcut running? Close it and run the installer again. ($($_.Exception.Message))"
        }
        Remove-Item -LiteralPath ($dest + '.old') -Force -ErrorAction SilentlyContinue
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
    Step-Spin

    # ---- PATH ---------------------------------------------------------------
    if (Add-DirToRegistryPath 'HKCU:\Environment' $installDir) {
        Send-EnvironmentChange
        $pathSegs = @(@('Added ', 'plain'), @($installDir, 'bold-yellow'), @(' to the user PATH. Open a new terminal to use it.', 'plain'))
    } else {
        $pathSegs = @(@($installDir, 'bold-yellow'), @(' is already on the user PATH.', 'plain'))
    }
    $newSession = Get-PathWithDir $env:Path $installDir
    if ($null -ne $newSession) { $env:Path = $newSession }
    Step-Spin

    # ---- Start menu and desktop shortcuts (failures are ignored) -------------
    $shortcuts = @()
    $hasMenuLnk = $false
    $hasDesktopLnk = $false
    try {
        $programs = [Environment]::GetFolderPath('Programs')
        if ($programs) {
            if (-not (Test-Path -LiteralPath $programs)) { New-Item -ItemType Directory -Path $programs -Force | Out-Null }
            $lnk = Join-Path $programs 'hdcut.lnk'
            New-HdcutShortcut $lnk $dest $installDir
            $shortcuts += $lnk
            $hasMenuLnk = $true
        }
    } catch { }
    try {
        $desktopDir = [Environment]::GetFolderPath('Desktop')
        if ($desktopDir -and (Test-Path -LiteralPath $desktopDir)) {
            $lnk = Join-Path $desktopDir 'hdcut.lnk'
            New-HdcutShortcut $lnk $dest $installDir
            $shortcuts += $lnk
            $hasDesktopLnk = $true
        }
    } catch { }
    Step-Spin

    # ---- .hdcut file association (per user; failures are warnings) -----------
    try {
        Register-HdcutFileType $dest
    } catch {
        $warnings += "Could not associate .hdcut files with hdcut ($($_.Exception.Message))."
    }
    try {
        Send-AssocChange
    } catch {
        $warnings += "Could not tell Explorer about the .hdcut association ($($_.Exception.Message)); it may need a restart or sign-out to show."
    }
    Step-Spin

    Stop-Spin

    # ---- warnings -----------------------------------------------------------
    foreach ($w in $warnings) { Write-Warn $w }

    # ---- summary ------------------------------------------------------------
    Write-Segments @(@('  Installed: ', 'gray'), @($dest, 'bold-yellow'))
    $shortcutLabel = '  Shortcut:  '
    foreach ($lnk in $shortcuts) {
        Write-Segments @(@($shortcutLabel, 'gray'), @($lnk, 'bold-yellow'))
        $shortcutLabel = ' ' * 13
    }
    Write-Segments (@(, @('  PATH:      ', 'gray')) + $pathSegs)
    Write-Host ''
    Write-Host 'Next steps:'
    if ($hasMenuLnk -and $hasDesktopLnk) { $where = 'from the Start menu or the desktop, or from a terminal' }
    elseif ($hasMenuLnk) { $where = 'from the Start menu, or from a terminal' }
    elseif ($hasDesktopLnk) { $where = 'from the desktop, or from a terminal' }
    else { $where = 'from a terminal' }
    Write-Segments @(@("  Start it ${where}: ", 'plain'), @('hdcut', 'bold-cyan'), @(' [video or project]', 'plain'))
}

$isFile = [bool]$PSCommandPath
try {
    Invoke-Install
} catch {
    if ($script:SpinOpen) { Write-Host ''; $script:SpinOpen = $false }
    Write-Segments @(@('ERROR:', 'error'), @(" $($_.Exception.Message)", 'plain'))
    # never "exit" under iex: it would close the user's terminal
    if ($isFile) { exit 1 }
}

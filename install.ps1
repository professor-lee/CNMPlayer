#Requires -Version 5.1

<#
.SYNOPSIS
  Installs CNMPlayer from a GitHub Release on Windows.

.DESCRIPTION
  Resolves one release tag (latest stable, or CNMPLAYER_VERSION), downloads
  the matching Windows archive and SHA256SUMS from the same tag, verifies the
  checksum, and installs a dedicated directory containing exactly:

    cnmplayer.exe
    LICENSE
    THIRD_PARTY_NOTICES.md
    .cnmplayer-install.json

  Default install directory: $env:LOCALAPPDATA\Programs\CNMPlayer
  Override:                  $env:CNMPLAYER_INSTALL_DIR
  Pin a published tag:       $env:CNMPLAYER_VERSION (vMAJOR.MINOR.PATCH)
  Optional Nerd Font:        $env:CNMPLAYER_FONT (auto: ask [Y/n], always: opt in, never: skip)
  Windows Terminal profile:  $env:CNMPLAYER_APPLY_FONT (separate consent: auto [y/N], always, never)

  The directory is only created or replaced when it is new, empty, or an
  exact CNMPlayer install (marker present and every file hash matches).
  Directories with unrelated files or reparse points are refused and left
  untouched. The new tree is staged on the same volume and switched in with
  directory renames, so a failed upgrade restores the previous files.

  Adds the install directory to the current session and user PATH, never the
  system PATH. No elevation or policy changes. Does not start the player.

.EXAMPLE
  irm https://cnmplayer.professorlee.work/install.ps1 | iex

.EXAMPLE
  $env:CNMPLAYER_INSTALL_DIR = 'D:\Apps\CNMPlayer'
  irm https://cnmplayer.professorlee.work/install.ps1 | iex
#>

# Invoke-Expression runs in the caller's scope. Keep functions and preferences
# local, and propagate failures without exiting the interactive shell.
& {
    $ErrorActionPreference = 'Stop'
    $cnmRepo = 'professor-lee/CNMPlayer'
    $cnmFiles = @('cnmplayer.exe', 'LICENSE', 'THIRD_PARTY_NOTICES.md')
    $cnmMarker = '.cnmplayer-install.json'
    $cnmFontName = 'JetBrainsMono Nerd Font Mono'
    $cnmFontHash = 'f2a5ea6cfab397445ffab00c0370927b66d61e560a05db5db271b42006381c1a'

    if (-not ('System.IO.Compression.ZipFile' -as [type])) {
        try { Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop }
        catch { Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop }
    }

    $cnmLive = $Host.Name -eq 'ConsoleHost' -and -not [Console]::IsErrorRedirected -and $env:TERM -ne 'dumb'
    $cnmSteps = @(
        'Checking environment'
        'Resolving release'
        'Downloading CNMPlayer'
        'Verifying & extracting'
        'Installing CNMPlayer'
        'Installing Nerd Font'
    )

    function Write-InstallProgress([int]$Step, [int]$Percent = -1) {
        $label = '[{0}/6] {1}' -f $Step, $cnmSteps[$Step - 1]
        if (-not $cnmLive -or $Percent -lt 0) {
            if ($Percent -le 0) { Write-Host $label }
            return
        }
        Write-ProgressBar $label $Percent
    }

    function Write-ProgressBar([string]$Label, [int]$Percent) {
        $cells = [int][Math]::Floor($Percent / 5)
        $bar = ('=' * $cells) + ('-' * (20 - $cells))
        [Console]::Error.Write(([char]13).ToString() + ('{0,-29} [{1}] {2,3}%' -f $Label, $bar, $Percent))
        if ($Percent -eq 100) { [Console]::Error.WriteLine() }
    }

    function Copy-Download($Source, $Destination, [long]$Length) {
        $buffer = [byte[]]::new(65536)
        $previous = -1
        while (($count = $Source.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $Destination.Write($buffer, 0, $count)
            if ($Length -gt 0) {
                $percent = [int][Math]::Floor(100.0 * $Destination.Position / $Length)
                if ($percent -ne $previous -and $percent -lt 100) {
                    Write-ProgressBar '  Downloading' $percent
                    $previous = $percent
                }
            }
            else {
                $kib = [Math]::Floor($Destination.Position / 1KB)
                if ($previous -lt 0 -or $kib -ge $previous + 256) {
                    [Console]::Error.Write(("`r  Downloading ... {0} KiB" -f $kib))
                    $previous = $kib
                }
            }
        }
        if ($Length -gt 0 -and $Destination.Position -ne $Length) { throw 'Incomplete download.' }
        if ($Length -gt 0) { Write-ProgressBar '  Downloading' 100 }
        else { [Console]::Error.WriteLine(("`r  Downloaded {0} bytes          " -f $Destination.Position)) }
    }

    function Get-PlatformSnapshot {
        $osArchitecture = $null
        try { $osArchitecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() } catch { $osArchitecture = $null }
        [pscustomobject]@{
            IsWindows = ([System.Environment]::OSVersion.Platform -eq [System.PlatformID]::Win32NT)
            Proc = $env:PROCESSOR_ARCHITECTURE
            Wow = $env:PROCESSOR_ARCHITEW6432
            Os = $osArchitecture
        }
    }

    function Resolve-TargetArchitecture($Snapshot) {
        if (-not $Snapshot.IsWindows) {
            throw 'Unsupported OS: the CNMPlayer Windows installer only runs on Windows. Nothing was installed.'
        }
        # Native OS architecture wins: Wow covers WOW64, Os covers emulated x64
        # processes on ARM64, and Proc is the last resort.
        foreach ($value in @($Snapshot.Wow, $Snapshot.Os, $Snapshot.Proc)) {
            switch -regex (([string]$value).Trim().ToUpperInvariant()) {
                '^(AMD64|X86_64|X64)$' { return 'amd64' }
                '^(ARM64|AARCH64)$' { return 'aarch64' }
            }
        }
        throw 'Unsupported architecture. CNMPlayer publishes Windows archives for amd64 and aarch64 only. Nothing was installed.'
    }

    function Get-InstallDirectory {
        $override = $env:CNMPLAYER_INSTALL_DIR
        if (-not [string]::IsNullOrWhiteSpace($override)) {
            try {
                # PowerShell's location can differ from the process working directory.
                $paths = $ExecutionContext.SessionState.Path
                $path = $override.Trim()
                if ($PWD.Provider.Name -ne 'FileSystem' -and -not [System.IO.Path]::IsPathRooted($path)) {
                    $path = [System.IO.Path]::Combine($paths.CurrentFileSystemLocation.ProviderPath, $path)
                }
                $provider = $drive = $null
                $resolved = $paths.GetUnresolvedProviderPathFromPSPath($path, [ref]$provider, [ref]$drive)
                if ($provider.Name -ne 'FileSystem') { throw 'Expected a FileSystem path.' }
                $full = [System.IO.Path]::GetFullPath($resolved).TrimEnd('\', '/')
            }
            catch { throw "Invalid CNMPLAYER_INSTALL_DIR '$override': $($_.Exception.Message)" }
            if (-not $full -or $full -ieq [System.IO.Path]::GetPathRoot($full).TrimEnd('\', '/')) { throw 'Choose a dedicated directory, not a volume root.' }
            return $full
        }
        if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
            throw 'LOCALAPPDATA is not set. Set CNMPLAYER_INSTALL_DIR to choose an install directory.'
        }
        [System.IO.Path]::GetFullPath((Join-Path (Join-Path $env:LOCALAPPDATA.Trim() 'Programs') 'CNMPlayer'))
    }

    function Assert-ReleaseTag($Tag) {
        if ($Tag -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+\z') {
            throw "Invalid release tag '$Tag'. Expected exactly vMAJOR.MINOR.PATCH; set CNMPLAYER_VERSION to a published release tag. Nothing was installed."
        }
    }

    function Resolve-ReleaseTag {
        if (-not [string]::IsNullOrWhiteSpace($env:CNMPLAYER_VERSION)) {
            $tag = $env:CNMPLAYER_VERSION.Trim()
            Assert-ReleaseTag $tag
            return $tag
        }
        $latest = Invoke-RestMethod -Uri "https://api.github.com/repos/$($cnmRepo)/releases/latest" -UseBasicParsing -MaximumRedirection 0 -TimeoutSec 15 -ErrorAction Stop
        $tag = [string]$latest.tag_name
        Assert-ReleaseTag $tag
        return $tag
    }

    function Get-ReleaseResponse([uri]$Uri) {
        # Windows PowerShell 5.1 cannot forbid HTTPS downgrades on automatic redirects.
        $request = [System.Net.WebRequest]::CreateHttp($Uri)
        $request.AllowAutoRedirect = $false
        $request.UserAgent = 'CNMPlayer-Installer'
        $request.Timeout = 15000
        $request.ReadWriteTimeout = 600000
        $request.GetResponse()
    }

    function Save-ReleaseAsset([uri]$Uri, $OutFile, [switch]$ShowProgress) {
        for ($hop = 0; $hop -le 5; $hop++) {
            if ($Uri.Scheme -ne 'https') { throw 'Refusing a non-HTTPS release download.' }
            $response = Get-ReleaseResponse $Uri
            try {
                $status = [int]$response.StatusCode
                if ($status -in 301, 302, 303, 307, 308) {
                    $location = $response.Headers['Location']
                    if (-not $location) { throw 'Release redirect has no Location header.' }
                    $Uri = [uri]::new($Uri, $location)
                    continue
                }
                if ($status -ne 200) { throw "Release download failed (HTTP $status)." }
                $file = [System.IO.File]::Open($OutFile, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write)
                try {
                    $stream = $response.GetResponseStream()
                    if ($ShowProgress -and $cnmLive) { Copy-Download $stream $file $response.ContentLength }
                    else { $stream.CopyTo($file) }
                }
                finally { $file.Dispose() }
                return
            }
            finally { $response.Dispose() }
        }
        throw 'Too many release download redirects.'
    }

    function Get-ExpectedArchiveHash($SumsPath, $ArchiveName) {
        # Count matching file names before validating the digest. A malformed
        # duplicate must not disappear just because it cannot supply a hash.
        $name = [regex]::Escape($ArchiveName)
        $target = '(^|[ \t])\*?' + $name + '([ \t]|$)'
        $found = @([System.IO.File]::ReadAllLines($SumsPath) -cmatch $target)
        if ($found.Count -ne 1) {
            throw "SHA256SUMS must contain exactly one entry for '$ArchiveName' (found $($found.Count)). Nothing was installed."
        }
        if ($found[0] -cmatch ('^([0-9A-Fa-f]{64})[ \t]+\*?' + $name + '[ \t]*$')) {
            return $matches[1].ToLowerInvariant()
        }
        throw "SHA256SUMS has an invalid entry for '$ArchiveName'. Nothing was installed."
    }

    function Expand-ReleaseArchive($ZipPath, $Destination) {
        $archive = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
        try {
            $entries = @($archive.Entries)
            if ($entries.Count -ne $cnmFiles.Count) {
                throw ('Release archive must contain exactly: ' + ($cnmFiles -join ', ') + '. Nothing was installed.')
            }
            foreach ($entry in $entries) {
                if ([string]::IsNullOrEmpty($entry.FullName) -or $entry.FullName -cne $entry.Name -or [System.IO.Path]::IsPathRooted($entry.FullName)) {
                    throw "Release archive contains an unexpected path '$($entry.FullName)'. Nothing was installed."
                }
                if ($entry.Length -le 0) { throw "Release archive entry '$($entry.FullName)' is empty. Nothing was installed." }
            }
            Write-InstallProgress 4 50
            foreach ($name in $cnmFiles) {
                $candidates = @($entries | Where-Object { $_.FullName -ceq $name })
                if ($candidates.Count -ne 1) { throw "Release archive must contain exactly one '$name'. Nothing was installed." }
                $entryStream = $candidates[0].Open()
                try {
                    $fileStream = [System.IO.File]::Open((Join-Path $Destination $name), [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write)
                    try { $entryStream.CopyTo($fileStream) } finally { $fileStream.Dispose() }
                }
                finally { $entryStream.Dispose() }
            }
        }
        finally { $archive.Dispose() }
    }

    function Get-InstallState($Directory) {
        if (-not (Test-Path -LiteralPath $Directory)) { return 'missing' }
        $root = Get-Item -LiteralPath $Directory -Force -ErrorAction Stop
        if (-not $root.PSIsContainer -or ($root.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Install path '$Directory' must be a real directory. Nothing was installed."
        }
        $entries = @(Get-ChildItem -LiteralPath $Directory -Force)
        if ($entries.Count -eq 0) { return 'empty' }

        $markerPath = Join-Path $Directory $cnmMarker
        if (-not (Test-Path -LiteralPath $markerPath)) {
            throw "Refusing to replace '$Directory': it contains files but no CNMPlayer install marker. Nothing was installed."
        }
        if ((Get-Item -LiteralPath $markerPath -Force).Attributes -band [System.IO.FileAttributes]::ReparsePoint) { throw 'Refusing a linked install marker.' }
        try { $marker = Get-Content -LiteralPath $markerPath -Raw | ConvertFrom-Json }
        catch { throw "Refusing to replace '$Directory': the install marker is unreadable. Nothing was installed." }

        $recorded = @()
        if ($null -ne $marker.files) { $recorded = @($marker.files.PSObject.Properties | ForEach-Object { $_.Name }) }
        if ($recorded.Count -ne $cnmFiles.Count) {
            throw "Refusing to replace '$Directory': the install marker does not describe exactly the CNMPlayer files. Nothing was installed."
        }
        foreach ($name in $cnmFiles) {
            if (@($recorded | Where-Object { $_ -ceq $name }).Count -ne 1) {
                throw "Refusing to replace '$Directory': the install marker does not describe exactly the CNMPlayer files. Nothing was installed."
            }
        }
        foreach ($entry in $entries) {
            if ($entry.Name -cne $cnmMarker -and -not ($cnmFiles -ccontains $entry.Name)) {
                throw "Refusing to replace '$Directory': it contains an unrelated item '$($entry.Name)'. Nothing was installed."
            }
            if ($entry.PSIsContainer -or ($entry.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Refusing to replace '$Directory': '$($entry.Name)' is not a regular file. Nothing was installed."
            }
        }
        foreach ($name in $cnmFiles) {
            if (-not (Test-Path -LiteralPath (Join-Path $Directory $name))) {
                throw "Refusing to replace '$Directory': the install marker lists '$name' but the file is missing. Nothing was installed."
            }
            $expected = @($marker.files.PSObject.Properties | Where-Object { $_.Name -ceq $name })[0].Value
            if (([string]$expected) -notmatch '^[0-9A-Fa-f]{64}$' -or (Get-FileHash -LiteralPath (Join-Path $Directory $name) -Algorithm SHA256).Hash.ToLowerInvariant() -cne ([string]$expected).ToLowerInvariant()) {
                throw "Refusing to replace '$Directory': '$name' was modified after installation. Nothing was installed."
            }
        }
        'owned'
    }

    function Write-InstallMarker($Directory, $Tag, $Architecture) {
        $files = [ordered]@{}
        foreach ($name in $cnmFiles) {
            $files[$name] = (Get-FileHash -LiteralPath (Join-Path $Directory $name) -Algorithm SHA256).Hash.ToLowerInvariant()
        }
        $marker = [ordered]@{
            schemaVersion = 1
            version = $Tag
            architecture = $Architecture
            installedAtUtc = [DateTime]::UtcNow.ToString('o')
            files = $files
        }
        [System.IO.File]::WriteAllText((Join-Path $Directory $cnmMarker), ($marker | ConvertTo-Json -Depth 4), (New-Object System.Text.UTF8Encoding($false)))
    }

    function Move-InstallTree($PayloadDir, $InstallDir, $Parent, [bool]$HadPrevious) {
        $backup = $null
        if ($HadPrevious) {
            $candidate = Join-Path $Parent ('.cnmplayer-backup-' + [Guid]::NewGuid().ToString('N'))
            try { [System.IO.Directory]::Move($InstallDir, $candidate); $backup = $candidate }
            catch { throw "Could not start the upgrade of '$InstallDir': $($_.Exception.Message). The previous installation was left in place." }
        }
        try {
            if ($backup) { $null = Get-InstallState $backup }
            [System.IO.Directory]::Move($PayloadDir, $InstallDir)
        }
        catch {
            $failure = $_.Exception.Message
            if ($backup) {
                try { [System.IO.Directory]::Move($backup, $InstallDir) }
                catch { throw "Installing to '$InstallDir' failed: $failure. Restoring the previous files also failed; they are intact at '$backup'. Move that directory back after fixing the problem." }
            }
            if ($HadPrevious) { throw "Installing to '$InstallDir' failed: $failure. The previous installation was left in place." }
            throw "Installing to '$InstallDir' failed: $failure. No previous installation was replaced."
        }
        if ($backup) {
            try {
                foreach ($name in ($cnmFiles + $cnmMarker)) { [System.IO.File]::Delete((Join-Path $backup $name)) }
                [System.IO.Directory]::Delete($backup)
            }
            catch { Write-Warning "Some previous CNMPlayer files could not be removed. Check the backup at: $backup" -WarningAction Continue }
        }
    }

    function Add-PathDirectory([string]$Current, [string]$Directory) {
        $separator = [System.IO.Path]::PathSeparator
        foreach ($entry in $Current.Split($separator)) {
            $item = [Environment]::ExpandEnvironmentVariables($entry.Trim().Trim('"'))
            if (-not [System.IO.Path]::IsPathRooted($item)) { continue }
            try { $item = [System.IO.Path]::GetFullPath($item).TrimEnd('\', '/') }
            catch { continue }
            if ($item -ieq $Directory) { return $Current }
        }
        if (-not $Current) { return $Directory }
        if ($Current.EndsWith([string]$separator)) { return $Current + $Directory }
        return $Current + $separator + $Directory
    }

    function Update-UserPath([string]$Directory) {
        # Environment.GetEnvironmentVariable expands %USERPROFILE%; keep the raw
        # registry value and its original type instead of freezing those entries.
        $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
        try {
            $old = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $updated = Add-PathDirectory $old $Directory
            if ($updated -ceq $old) { return }
            $kind = if ($null -eq $old) { [Microsoft.Win32.RegistryValueKind]::ExpandString } else { $key.GetValueKind('Path') }
            $key.SetValue('Path', $updated, $kind)
        }
        finally { $key.Dispose() }

        # Notify Explorer so terminals opened from it inherit the new user PATH.
        if (-not ('CNMPlayer.EnvironmentChange' -as [type])) {
            Add-Type -Namespace CNMPlayer -Name EnvironmentChange -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr hwnd, uint message, System.UIntPtr wParam, string lParam, uint flags, uint timeout, out System.UIntPtr result);
'@
        }
        $ignored = [UIntPtr]::Zero
        [void][CNMPlayer.EnvironmentChange]::SendMessageTimeout([IntPtr]0xffff, 0x1a, [UIntPtr]::Zero, 'Environment', 2, 1000, [ref]$ignored)
    }

    function Register-InstallDirectory([string]$Directory) {
        if ($Directory.Contains([string][System.IO.Path]::PathSeparator)) {
            Write-Warning 'The install directory contains a PATH separator.' -WarningAction Continue
            return $false
        }
        # The directory switch has committed. Neither PATH update depends on the other.
        $registered = $true
        try { $env:PATH = Add-PathDirectory $env:PATH $Directory }
        catch {
            $registered = $false
            Write-Warning "Installed successfully, but could not update the current session PATH. $($_.Exception.Message)" -WarningAction Continue
        }
        try { Update-UserPath $Directory }
        catch {
            $registered = $false
            Write-Warning "Installed successfully, but could not update or broadcast your user PATH. Check '$Directory' in your user PATH. $($_.Exception.Message)" -WarningAction Continue
        }
        return $registered
    }

    function Test-RemoteTerminal {
        return ($env:SSH_TTY -or $env:SSH_CLIENT -or $env:SSH_CONNECTION -or $env:WSL_INTEROP -or $env:WSL_DISTRO_NAME -or
            $env:SESSIONNAME -like 'RDP-*' -or (Get-Variable PSSenderInfo -ValueOnly -ErrorAction SilentlyContinue))
    }

    function Get-CompatibleFont {
        Add-Type -AssemblyName PresentationCore
        $faces = [System.Windows.Media.Fonts]::SystemTypefaces
        if (-not $faces.Count) { throw 'Could not enumerate installed fonts.' }
        $icons = 0xf004, 0xf00c, 0xf019, 0xf01e, 0xf048, 0xf04b, 0xf04c, 0xf051, 0xf074, 0xf08a, 0xf08f, 0xf0b6
        $found = $null
        foreach ($face in $faces) {
            $family = $face.FontFamily.Source
            if ($family -notmatch 'Nerd ?Font|NF[MP]?([, -]|$)') { continue }
            $glyphs = $null
            if (-not $face.TryGetGlyphTypeface([ref]$glyphs)) { continue }
            $map = $glyphs.CharacterToGlyphMap
            $complete = $true
            foreach ($code in $icons) {
                if (-not $map[$code]) { $complete = $false; break }
            }
            if (-not $complete) { continue }
            # A symbols-only font supplies the icons but is not a replacement text face.
            if ($null -eq $found) { $found = '' }
            if (-not $map[65] -or $family -match 'Symbol|Propo|NFP$') { continue }
            if ($family -eq $cnmFontName) { return $family }
            if (-not $found) { $found = $family }
        }
        return $found
    }

    function Read-FontAnswer($Question) {
        # A real empty answer is consent to install. Unavailable input is not.
        if ($Host.Name -ne 'ConsoleHost' -or [Console]::IsInputRedirected -or [Console]::IsOutputRedirected) {
            Write-Host 'Nerd Font: no interactive terminal.'
            return $null
        }
        Read-Host $Question
    }

    # Keep source offsets for one surgical edit. ConvertTo-Json on the whole
    # document would discard JSONC comments and can truncate nested settings.
    function Read-SettingNode($Reader, [int]$Depth = 0) {
        if ($Depth -gt 64 -or $Reader.Pos -ge $Reader.Tokens.Count) { throw 'Invalid terminal settings.' }
        $token = $Reader.Tokens[$Reader.Pos++]
        $node = @{ Token = $token }
        $object = $token.Value -ceq '{'
        if ($object -or $token.Value -ceq '[') {
            $end = if ($object) { '}' } else { ']' }
            $node.Items = @{}
            while ($Reader.Tokens[$Reader.Pos].Value -cne $end) {
                if ($object) {
                    $key = $Reader.Tokens[$Reader.Pos++].Value
                    if ($key -cnotmatch '^"([^"\\]*)"$' -or $Reader.Tokens[$Reader.Pos++].Value -cne ':') {
                        throw 'Unsupported terminal setting key.'
                    }
                    $key = $Matches[1]
                    if ($node.Items.ContainsKey($key)) { throw 'Duplicate terminal setting.' }
                }
                else { $key = $node.Items.Count }
                $node.Items[$key] = Read-SettingNode $Reader ($Depth + 1)
                if ($Reader.Tokens[$Reader.Pos].Value -ceq ',') { $Reader.Pos++ }
                elseif ($Reader.Tokens[$Reader.Pos].Value -cne $end) { throw 'Invalid terminal settings separator.' }
            }
            $Reader.Pos++
        }
        elseif ($token.Value[0] -eq '"') {
            $node.Text = $token.Value.Substring(1, $token.Length - 2)
        }
        elseif ($token.Value -cnotmatch '^(?:true|false|null|-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[Ee][+-]?[0-9]+)?)$') {
            throw 'Invalid terminal setting value.'
        }
        return $node
    }

    function Get-ProfileFontEdit([string]$Text, [guid]$ProfileId, [string]$Family) {
        $pattern = '(?s)//[^\r\n]*|/\*.*?\*/|"(?:[^"\\\x00-\x1f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"|[^\s{}\[\],:"/]+|\S'
        $tokens = @([regex]::Matches($Text, $pattern) | Where-Object { $_.Value -notmatch '^/(?:/|\*)' })
        $reader = @{ Tokens = $tokens; Pos = 0 }
        $root = Read-SettingNode $reader
        if ($reader.Pos -ne $tokens.Count -or $root.Items.profiles.Items.list.Token.Value -cne '[') {
            throw 'Expected a Windows Terminal profiles list.'
        }
        $profiles = $root.Items.profiles.Items
        $active = @($profiles.list.Items.Values | Where-Object { ($_.Items.guid.Text -as [guid]) -eq $ProfileId })
        if ($active.Count -ne 1) { throw 'Cannot identify the current Windows Terminal profile.' }
        $profile = $active[0]
        $defaults = $profiles.defaults.Items
        $font = $profile.Items.font
        if ($profile.Items.fontFace -or $defaults.fontFace -or ($font -and $font.Token.Value -cne '{')) {
            throw 'Unsupported Windows Terminal font configuration.'
        }
        $face = $font.Items.face
        $effective = if ($face) { $face } else { $defaults.font.Items.face }
        if ($effective -and (-not $effective.Text -or $effective.Text -match '[\\\p{C}]')) { throw 'Unrecognized font face.' }
        $current = if ($effective) { $effective.Text } else { '(terminal default)' }
        if ($face) {
            $start = $face.Token.Index
            $length = $face.Token.Length
            $replacement = '"' + $Family + '"'
        }
        else {
            $parent = if ($font) { $font } else { $profile }
            $start = $parent.Token.Index + 1
            $length = 0
            $replacement = '"face": "' + $Family + '"'
            if (-not $font) { $replacement = '"font": {' + $replacement + '}' }
            if ($parent.Items.psbase.Count) { $replacement += ',' }
        }
        return @{
            Name = $profile.Items.name.Text -replace '\p{C}', ''
            Current = $current
            Updated = $Text.Remove($start, $length).Insert($start, $replacement)
        }
    }

    function Set-TerminalFont([string]$Family) {
        $apply = $env:CNMPLAYER_APPLY_FONT
        if (-not $apply) { $apply = 'auto' }
        if ($apply -cnotin 'auto', 'always', 'never') { throw 'Expected CNMPLAYER_APPLY_FONT=auto, always or never.' }
        if ($apply -ceq 'never' -or -not $env:WT_SESSION -or -not ($env:WT_PROFILE_ID -as [guid]) -or
            $env:TMUX -or $env:STY -or $env:ZELLIJ -or $env:VSCODE_PID -or
            ($env:TERM_PROGRAM -and $env:TERM_PROGRAM -ne 'Windows_Terminal') -or
            $Family -notmatch '^[A-Za-z0-9][A-Za-z0-9 ._()+-]{0,120}\z') { return $false }
        $locations = @(
            'Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json'
            'Packages\Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe\LocalState\settings.json'
            'Microsoft\Windows Terminal\settings.json'
        )
        $files = @($locations | ForEach-Object { Join-Path $env:LOCALAPPDATA $_ } | Where-Object { [IO.File]::Exists($_) })
        if ($files.Count -ne 1) { return $false }
        $path = $files[0]
        $file = Get-Item -LiteralPath $path -Force
        if ($file.Length -gt 4MB -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            ($file.Directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $false }
        $utf8 = [Text.UTF8Encoding]::new($false, $true)
        $original = $utf8.GetString([IO.File]::ReadAllBytes($path))
        $json = $original.TrimStart([char]0xfeff)
        $edit = Get-ProfileFontEdit $json $env:WT_PROFILE_ID $Family
        if ($edit.Current -match 'Nerd ?Font|\bNF[MP]?\b') {
            Write-Host 'Nerd Font: already selected in this Windows Terminal profile.'
            return $true
        }
        Write-Host "Windows Terminal: $($edit.Name) ($env:WT_PROFILE_ID) in $path"
        Write-Host "Current font: $($edit.Current)  New font: $Family"
        if ($apply -ceq 'auto') {
            $answer = Read-FontAnswer 'Apply this font to the current Windows Terminal profile? [y/N]'
            if ($answer -notmatch '^(y|yes)$') { return $false }
        }
        $stem = $path + '.cnmplayer-' + [guid]::NewGuid().ToString('N')
        $temp = $stem + '.tmp'
        $backup = $stem + '.bak'
        try {
            [IO.File]::WriteAllText($temp, $original.Substring(0, $original.Length - $json.Length) + $edit.Updated, $utf8)
            if (([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint) -or
                -not $original.Equals($utf8.GetString([IO.File]::ReadAllBytes($path)))) {
                throw 'Windows Terminal settings changed during setup.'
            }
            [IO.File]::Replace($temp, $path, $backup)
        }
        finally { [IO.File]::Delete($temp) }
        Write-Host "Terminal font configured. Reopen Windows Terminal. To undo, copy $backup back to $path."
        return $true
    }

    function Select-UserFont([string]$Family) {
        try { if (Set-TerminalFont $Family) { return } }
        catch { Write-Warning "Terminal font not configured. $($_.Exception.Message)" -WarningAction Continue }
        if (-not $Family) { $Family = 'a compatible Nerd Font' }
        Write-Host "If icons are missing, reopen your terminal and select '$Family' (Windows Terminal: Settings > Profiles > Appearance > Font face)."
    }

    function Register-UserFont($Path) {
        $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Software\Microsoft\Windows NT\CurrentVersion\Fonts')
        try {
            $entry = "$cnmFontName (TrueType)"
            if ($null -ne $key.GetValue($entry)) { throw "Leaving the existing font registration for $entry untouched." }
            $key.SetValue($entry, $Path, [Microsoft.Win32.RegistryValueKind]::String)
        }
        finally { $key.Dispose() }
    }

    function Enable-UserFont($Path) {
        if (-not ('CNMPlayer.FontChange' -as [type])) {
            Add-Type -Namespace CNMPlayer -Name FontChange -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("gdi32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern int AddFontResource(string path);
[System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr hwnd, uint message, System.UIntPtr wParam, System.IntPtr lParam, uint flags, uint timeout, out System.UIntPtr result);
'@
        }
        if ([CNMPlayer.FontChange]::AddFontResource($Path) -eq 0) { throw 'Font activation failed.' }
        $ignored = [UIntPtr]::Zero
        [void][CNMPlayer.FontChange]::SendMessageTimeout([IntPtr]0xffff, 0x1d, [UIntPtr]::Zero, [IntPtr]::Zero, 2, 1000, [ref]$ignored)
    }

    function Install-OptionalFont($Stage) {
        $mode = $env:CNMPLAYER_FONT
        if (-not $mode) { $mode = 'auto' }
        if ($mode -ceq 'never') { Write-Host 'Nerd Font: skipped (CNMPLAYER_FONT=never).'; return }
        if ($mode -cnotin 'auto', 'always') { throw 'Expected CNMPLAYER_FONT=auto, always or never.' }
        if (Test-RemoteTerminal) {
            Write-Host 'Nerd Font: remote session. Install and select a Nerd Font on the machine running your terminal.'
            return
        }
        $installed = Get-CompatibleFont
        if ($null -ne $installed) {
            Write-Host 'Nerd Font: compatible font already installed. Skipping download.'
            Select-UserFont $installed
            return
        }
        $dir = Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Fonts'
        $name = 'JetBrainsMonoNerdFontMono-Regular.ttf'
        $dest = Join-Path $dir $name
        if (Test-Path -LiteralPath $dest) {
            Write-Host "Nerd Font: leaving existing $dest untouched. Check your terminal font settings."
            return
        }
        if ($mode -ceq 'auto') {
            $answer = Read-FontAnswer "No compatible Nerd Font found. Install $cnmFontName Regular for this user (2.6 MB)? [Y/n]"
            if ($null -eq $answer -or $answer -notmatch '^(|y|yes)$') {
                Write-Host 'Nerd Font: skipped.'
                return
            }
        }

        $file = Join-Path $Stage $name
        Save-ReleaseAsset 'https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.5.1/patched-fonts/JetBrainsMono/Ligatures/JetBrainsMonoNerdFontMono-Regular.ttf' $file -ShowProgress
        if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $cnmFontHash) { throw 'Nerd Font checksum mismatch.' }
        [void][IO.Directory]::CreateDirectory($dir)
        [IO.File]::Copy($file, $dest, $false)
        try { Register-UserFont $dest }
        catch { [IO.File]::Delete($dest); throw }
        Write-Host "Installed $cnmFontName Regular."
        Write-Host 'This shared user font is kept when you uninstall CNMPlayer.'
        try { Enable-UserFont $dest }
        catch {
            Write-Warning "Sign out and back in, then select '$cnmFontName' manually. $($_.Exception.Message)" -WarningAction Continue
            return
        }
        Select-UserFont $cnmFontName
    }

    function Invoke-CNMPlayerInstaller {
        Write-InstallProgress 1 0
        $architecture = Resolve-TargetArchitecture (Get-PlatformSnapshot)
        Write-InstallProgress 1 33
        $installDir = Get-InstallDirectory
        Write-InstallProgress 1 67
        $null = Get-InstallState $installDir
        Write-InstallProgress 1 100
        Write-InstallProgress 2 0
        $tag = Resolve-ReleaseTag
        Write-InstallProgress 2 50

        $parent = [System.IO.Path]::GetDirectoryName($installDir)
        if ([string]::IsNullOrWhiteSpace($parent)) { $parent = [System.IO.Path]::GetPathRoot($installDir) }
        if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }

        $stage = Join-Path $parent ('.cnmplayer-stage-' + [Guid]::NewGuid().ToString('N'))
        try {
            New-Item -ItemType Directory -Path $stage | Out-Null
            $archiveName = 'CNMPlayer_' + $tag + '_windows_' + $architecture + '.zip'
            $baseUri = 'https://github.com/' + $cnmRepo + '/releases/download/' + $tag

            $sumsPath = Join-Path $stage 'SHA256SUMS'
            Save-ReleaseAsset ($baseUri + '/SHA256SUMS') $sumsPath
            $expectedHash = Get-ExpectedArchiveHash $sumsPath $archiveName
            Write-InstallProgress 2 100

            $archivePath = Join-Path $stage $archiveName
            Write-InstallProgress 3
            Save-ReleaseAsset ($baseUri + '/' + $archiveName) $archivePath -ShowProgress
            Write-InstallProgress 4 0
            $actualHash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actualHash -cne $expectedHash) {
                throw "Checksum mismatch for $archiveName (expected $expectedHash, got $actualHash). Nothing was installed."
            }

            Write-InstallProgress 4 25
            $payload = Join-Path $stage 'payload'
            New-Item -ItemType Directory -Path $payload | Out-Null
            Expand-ReleaseArchive $archivePath $payload
            Write-InstallProgress 4 75
            Write-InstallMarker $payload $tag $architecture
            Write-InstallProgress 4 100

            Write-InstallProgress 5 0
            $state = Get-InstallState $installDir
            Move-InstallTree $payload $installDir $parent ($state -ne 'missing')
            Write-InstallProgress 5 50

            $binaryPath = Join-Path $installDir 'cnmplayer.exe'
            $startCommand = 'cnmplayer'
            if (-not (Register-InstallDirectory $installDir)) {
                $escaped = [System.Management.Automation.Language.CodeGeneration]::EscapeSingleQuotedStringContent($binaryPath)
                $startCommand = "& '$escaped'"
            }
            Write-InstallProgress 5 100
            Write-InstallProgress 6
            try { Install-OptionalFont $stage }
            catch { Write-Warning "Optional font setup failed. Select a Nerd Font manually in your terminal. $($_.Exception.Message)" -WarningAction Continue }
            [pscustomobject]@{
                StartCommand = $startCommand
                Version = $tag
                Architecture = $architecture
                InstallDir = $installDir
                BinaryPath = $binaryPath
                Reinstalled = ($state -eq 'owned')
            }
        }
        finally {
            if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }
        }
    }

    if ($MyInvocation.InvocationName -ne '.') {
        try { $result = Invoke-CNMPlayerInstaller }
        catch {
            if ($cnmLive) { [Console]::Error.WriteLine() }
            throw
        }
        Write-Host ("Installed CNMPlayer {0} ({1}) to {2}" -f $result.Version, $result.Architecture, $result.InstallDir)
        foreach ($name in $cnmFiles) { Write-Host ('  ' + (Join-Path $result.InstallDir $name)) }
        Write-Host ('  ' + (Join-Path $result.InstallDir $cnmMarker))
        Write-Host ("Run {0} to start." -f $result.StartCommand)
        Write-Host 'Re-run the same command to upgrade or reinstall.'
        Write-Host 'To uninstall, delete only the files listed above and remove the install directory from your user PATH.'
    }
}

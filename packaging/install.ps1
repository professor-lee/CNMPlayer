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

  The directory is only created or replaced when it is new, empty, or an
  exact CNMPlayer install (marker present and every file hash matches).
  Directories with unrelated files or reparse points are refused and left
  untouched. The new tree is staged on the same volume and switched in with
  directory renames, so a failed upgrade restores the previous files.

  No administrator rights, no execution-policy changes, no permanent PATH
  changes, and the player is never started. Re-run the same command to
  upgrade or reinstall.

.EXAMPLE
  # From an empty directory, download the attachment and run it only on success.
  irm https://github.com/professor-lee/CNMPlayer/releases/latest/download/install.ps1 -UseBasicParsing -OutFile cnmplayer-install.ps1; if ($?) { .\cnmplayer-install.ps1 }

.EXAMPLE
  # Install into a custom directory.
  $env:CNMPLAYER_INSTALL_DIR = 'D:\Apps\CNMPlayer'
  .\cnmplayer-install.ps1
#>

$ErrorActionPreference = 'Stop'
$script:Repo = 'professor-lee/CNMPlayer'
$script:Files = @('cnmplayer.exe', 'LICENSE', 'THIRD_PARTY_NOTICES.md')
$script:Marker = '.cnmplayer-install.json'

if (-not ('System.IO.Compression.ZipFile' -as [type])) {
    try { Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop }
    catch { Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop }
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
    $latest = Invoke-RestMethod -Uri "https://api.github.com/repos/$($script:Repo)/releases/latest" -UseBasicParsing -MaximumRedirection 0 -TimeoutSec 15 -ErrorAction Stop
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

function Save-ReleaseAsset([uri]$Uri, $OutFile) {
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
            try { $response.GetResponseStream().CopyTo($file) } finally { $file.Dispose() }
            return
        }
        finally { $response.Dispose() }
    }
    throw 'Too many release download redirects.'
}

function Get-ExpectedArchiveHash($SumsPath, $ArchiveName) {
    $found = @()
    foreach ($line in [System.IO.File]::ReadAllLines($SumsPath)) {
        if ($line -cmatch '^([0-9A-Fa-f]{64})[ \t]+\*?(.+?)[ \t]*$' -and $matches[2] -ceq $ArchiveName) {
            $found += $matches[1].ToLowerInvariant()
        }
    }
    if ($found.Count -ne 1) {
        throw "SHA256SUMS must contain exactly one entry for '$ArchiveName' (found $($found.Count)). Nothing was installed."
    }
    $found[0]
}

function Expand-ReleaseArchive($ZipPath, $Destination) {
    $archive = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        $entries = @($archive.Entries)
        if ($entries.Count -ne $script:Files.Count) {
            throw ('Release archive must contain exactly: ' + ($script:Files -join ', ') + '. Nothing was installed.')
        }
        foreach ($entry in $entries) {
            if ([string]::IsNullOrEmpty($entry.FullName) -or $entry.FullName -cne $entry.Name -or [System.IO.Path]::IsPathRooted($entry.FullName)) {
                throw "Release archive contains an unexpected path '$($entry.FullName)'. Nothing was installed."
            }
            if ($entry.Length -le 0) { throw "Release archive entry '$($entry.FullName)' is empty. Nothing was installed." }
        }
        foreach ($name in $script:Files) {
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

    $markerPath = Join-Path $Directory $script:Marker
    if (-not (Test-Path -LiteralPath $markerPath)) {
        throw "Refusing to replace '$Directory': it contains files but no CNMPlayer install marker. Nothing was installed."
    }
    if ((Get-Item -LiteralPath $markerPath -Force).Attributes -band [System.IO.FileAttributes]::ReparsePoint) { throw 'Refusing a linked install marker.' }
    try { $marker = Get-Content -LiteralPath $markerPath -Raw | ConvertFrom-Json }
    catch { throw "Refusing to replace '$Directory': the install marker is unreadable. Nothing was installed." }

    $recorded = @()
    if ($null -ne $marker.files) { $recorded = @($marker.files.PSObject.Properties | ForEach-Object { $_.Name }) }
    if ($recorded.Count -ne $script:Files.Count) {
        throw "Refusing to replace '$Directory': the install marker does not describe exactly the CNMPlayer files. Nothing was installed."
    }
    foreach ($name in $script:Files) {
        if (@($recorded | Where-Object { $_ -ceq $name }).Count -ne 1) {
            throw "Refusing to replace '$Directory': the install marker does not describe exactly the CNMPlayer files. Nothing was installed."
        }
    }
    foreach ($entry in $entries) {
        if ($entry.Name -cne $script:Marker -and -not ($script:Files -ccontains $entry.Name)) {
            throw "Refusing to replace '$Directory': it contains an unrelated item '$($entry.Name)'. Nothing was installed."
        }
        if ($entry.PSIsContainer -or ($entry.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing to replace '$Directory': '$($entry.Name)' is not a regular file. Nothing was installed."
        }
    }
    foreach ($name in $script:Files) {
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
    foreach ($name in $script:Files) {
        $files[$name] = (Get-FileHash -LiteralPath (Join-Path $Directory $name) -Algorithm SHA256).Hash.ToLowerInvariant()
    }
    $marker = [ordered]@{
        schemaVersion = 1
        version = $Tag
        architecture = $Architecture
        installedAtUtc = [DateTime]::UtcNow.ToString('o')
        files = $files
    }
    [System.IO.File]::WriteAllText((Join-Path $Directory $script:Marker), ($marker | ConvertTo-Json -Depth 4), (New-Object System.Text.UTF8Encoding($false)))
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
            foreach ($name in ($script:Files + $script:Marker)) { [System.IO.File]::Delete((Join-Path $backup $name)) }
            [System.IO.Directory]::Delete($backup)
        }
        catch { Write-Warning "The previous CNMPlayer files could not be removed (they may be in use) and are kept at: $backup" }
    }
}

function Invoke-CNMPlayerInstaller {
    $architecture = Resolve-TargetArchitecture (Get-PlatformSnapshot)
    $installDir = Get-InstallDirectory
    $null = Get-InstallState $installDir
    $tag = Resolve-ReleaseTag

    $parent = [System.IO.Path]::GetDirectoryName($installDir)
    if ([string]::IsNullOrWhiteSpace($parent)) { $parent = [System.IO.Path]::GetPathRoot($installDir) }
    if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }

    $stage = Join-Path $parent ('.cnmplayer-stage-' + [Guid]::NewGuid().ToString('N'))
    try {
        New-Item -ItemType Directory -Path $stage | Out-Null
        $archiveName = 'CNMPlayer_' + $tag + '_windows_' + $architecture + '.zip'
        $baseUri = 'https://github.com/' + $script:Repo + '/releases/download/' + $tag

        $sumsPath = Join-Path $stage 'SHA256SUMS'
        Save-ReleaseAsset ($baseUri + '/SHA256SUMS') $sumsPath
        $expectedHash = Get-ExpectedArchiveHash $sumsPath $archiveName

        $archivePath = Join-Path $stage $archiveName
        Save-ReleaseAsset ($baseUri + '/' + $archiveName) $archivePath
        $actualHash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -cne $expectedHash) {
            throw "Checksum mismatch for $archiveName (expected $expectedHash, got $actualHash). Nothing was installed."
        }

        $payload = Join-Path $stage 'payload'
        New-Item -ItemType Directory -Path $payload | Out-Null
        Expand-ReleaseArchive $archivePath $payload
        Write-InstallMarker $payload $tag $architecture

        $state = Get-InstallState $installDir
        Move-InstallTree $payload $installDir $parent ($state -ne 'missing')

        $onPath = $false
        if (-not [string]::IsNullOrEmpty($env:PATH)) {
            foreach ($entry in $env:PATH.Split([System.IO.Path]::PathSeparator)) {
                if ([string]::IsNullOrWhiteSpace($entry)) { continue }
                try { $resolved = [System.IO.Path]::GetFullPath($entry.Trim()).TrimEnd('\', '/') }
                catch { continue }
                if ($resolved -ieq $installDir.TrimEnd('\', '/')) { $onPath = $true; break }
            }
        }
        [pscustomobject]@{
            Version = $tag
            Architecture = $architecture
            InstallDir = $installDir
            BinaryPath = (Join-Path $installDir 'cnmplayer.exe')
            Reinstalled = ($state -eq 'owned')
            PathContainsInstallDir = $onPath
        }
    }
    finally {
        if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

if ($MyInvocation.InvocationName -ne '.') {
    try {
        $result = Invoke-CNMPlayerInstaller
        Write-Host ("Installed CNMPlayer {0} ({1}) to {2}" -f $result.Version, $result.Architecture, $result.InstallDir)
        foreach ($name in $script:Files) { Write-Host ('  ' + (Join-Path $result.InstallDir $name)) }
        Write-Host ('  ' + (Join-Path $result.InstallDir $script:Marker))
        if (-not $result.PathContainsInstallDir) {
            Write-Host ''
            Write-Host 'That directory is not on PATH. Add it to your user PATH in System Properties if you want to run cnmplayer from any terminal.'
        }
        Write-Host ''
        Write-Host 'Re-run the same command to upgrade or reinstall. To uninstall, delete only the files listed above.'
        exit 0
    }
    catch {
        [Console]::Error.WriteLine('install.ps1: ' + $_.Exception.Message)
        exit 1
    }
}

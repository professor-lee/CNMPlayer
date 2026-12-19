#Requires -Version 5.1
<#
  Tests for ../../packaging/install.ps1.

  Default (no environment): fully offline, isolated fixtures, stubbed platform
  and transport. Run with:
    pwsh -NoProfile -File .github/scripts/test_install_windows.ps1
    powershell -NoProfile -File .github/scripts/test_install_windows.ps1

  Native release acceptance (Windows release runners): when both
  CNMPLAYER_TEST_ARCHIVE and CNMPLAYER_TEST_BINARY are absolute paths, an
  additional case uses the real Windows OS/architecture, replaces only the
  network with the supplied archive, installs it into a temp directory, and
  verifies the installed cnmplayer.exe hash and both notice files.
#>

$ErrorActionPreference = 'Stop'
if (-not ('System.IO.Compression.ZipFile' -as [type])) {
    try { Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop }
    catch { Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop }
}
$installScriptPath = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../packaging/install.ps1'))
$tokens = $parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($installScriptPath, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors) { throw $parseErrors[0] }
# Dot-source the isolated installer body so fixtures can replace its transport
# without leaking functions from an actual Invoke-Expression invocation.
$body = $ast.EndBlock.Statements[0].PipelineElements[0].CommandElements[0].ScriptBlock.GetScriptBlock()
. $body

function Update-UserPath($Directory) {
    $script:UserPath = Add-PathDirectory $script:UserPath $Directory
}

$script:RealPlatformSnapshot = ${function:Get-PlatformSnapshot}
$script:Platform = $null
$script:Fixtures = $null
$script:Latest = $null
$script:Uris = New-Object System.Collections.ArrayList
$script:NativeMode = $false
$script:Native = $null
$script:Tests = 0
$script:Failures = 0

function Get-PlatformSnapshot {
    if ($script:NativeMode) { return & $script:RealPlatformSnapshot }
    $script:Platform
}

function Invoke-RestMethod {
    [CmdletBinding()]
    param([uri]$Uri, [switch]$UseBasicParsing, [int]$MaximumRedirection, [int]$TimeoutSec)
    [void]$script:Uris.Add($Uri.AbsoluteUri)
    if ($Uri.AbsoluteUri -cne 'https://api.github.com/repos/professor-lee/CNMPlayer/releases/latest') { throw "stub: unexpected URL $Uri" }
    if ($script:NativeMode) { return [pscustomobject]@{ tag_name = $script:Native.Tag } }
    return [pscustomobject]@{ tag_name = $script:Latest }
}

function Get-ReleaseResponse([uri]$Uri) {
    $url = $Uri.AbsoluteUri
    [void]$script:Uris.Add($url)
    if ($url -ceq 'https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.5.1/patched-fonts/JetBrainsMono/Ligatures/JetBrainsMonoNerdFontMono-Regular.ttf') {
        $file = Join-Path $script:Fixtures 'font.ttf'
        if (-not (Test-Path -LiteralPath $file)) { throw 'stub: HTTP 404 font' }
    }
    elseif ($script:NativeMode) {
        $base = 'https://github.com/professor-lee/CNMPlayer/releases/download/' + $script:Native.Tag + '/'
        if ($url -ceq ($base + 'SHA256SUMS')) { $file = $script:Native.Sums }
        elseif ($url -ceq ($base + $script:Native.Name)) { $file = $script:Native.Archive }
        else { throw "stub: unexpected URL $url" }
    }
    elseif ($url -cmatch '^https://github\.com/professor-lee/CNMPlayer/releases/download/(?<tag>[^/]+)/(?<name>[^/]+)$') {
        $file = Join-Path (Join-Path $script:Fixtures $matches['tag']) $matches['name']
        if (-not (Test-Path -LiteralPath $file)) { throw "stub: HTTP 404 $url" }
    }
    else { throw "stub: unexpected URL $url" }
    $response = [pscustomobject]@{ StatusCode = 200; Stream = [System.IO.File]::OpenRead($file) }
    $response | Add-Member ScriptMethod GetResponseStream { $this.Stream }
    $response | Add-Member ScriptMethod Dispose { $this.Stream.Dispose() }
    return $response
}

function Assert-Equal($Expected, $Actual, $Name) {
    if ([string]$Expected -cne [string]$Actual) { throw "$Name`: expected '$Expected', got '$Actual'" }
}
function Assert-True([bool]$Condition, $Name) { if (-not $Condition) { throw "$Name`: assertion failed" } }
function Assert-Contains([string]$Text, [string]$Needle, $Name) {
    if ($Text.IndexOf($Needle, [System.StringComparison]::OrdinalIgnoreCase) -lt 0) { throw "$Name`: '$Needle' not found" }
}
function Assert-Throws([scriptblock]$Body, [string]$Pattern, $Name) {
    $threw = $false
    try { & $Body }
    catch {
        $threw = $true
        if ($_.Exception.Message -notmatch $Pattern) { throw "$Name`: error '$($_.Exception.Message)' did not match '$Pattern'" }
    }
    if (-not $threw) { throw "$Name`: expected an exception" }
}
function Test-Case($Name, [scriptblock]$Body) {
    $script:Tests++
    $root = Join-Path ([System.IO.Path]::GetTempPath()) ('cnmplayer-powershell-test-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $root | Out-Null
    $savedPath = $env:PATH
    $savedVersion = $env:CNMPLAYER_VERSION
    $savedDir = $env:CNMPLAYER_INSTALL_DIR
    $savedLocalAppData = $env:LOCALAPPDATA
    $savedFont = $env:CNMPLAYER_FONT
    $terminalEnv = @{}
    foreach ($key in 'CNMPLAYER_APPLY_FONT', 'WT_SESSION', 'WT_PROFILE_ID', 'TERM_PROGRAM', 'VSCODE_PID', 'TMUX', 'STY', 'ZELLIJ', 'SSH_TTY', 'SSH_CLIENT', 'SSH_CONNECTION', 'WSL_INTEROP', 'WSL_DISTRO_NAME', 'SESSIONNAME') {
        $terminalEnv[$key] = [Environment]::GetEnvironmentVariable($key)
        [Environment]::SetEnvironmentVariable($key, $null)
    }
    $script:UserPath = ''
    try {
        $env:CNMPLAYER_FONT = 'never'
        & $Body $root
        Write-Host "PASS  $Name"
    }
    catch {
        $script:Failures++
        Write-Host "FAIL  $Name"
        Write-Host ("      " + $_.Exception.Message)
    }
    finally {
        $env:PATH = $savedPath
        $env:CNMPLAYER_VERSION = $savedVersion
        $env:CNMPLAYER_INSTALL_DIR = $savedDir
        $env:LOCALAPPDATA = $savedLocalAppData
        $env:CNMPLAYER_FONT = $savedFont
        foreach ($key in $terminalEnv.Keys) { [Environment]::SetEnvironmentVariable($key, $terminalEnv[$key]) }
        $script:NativeMode = $false
        Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Init($Root, [string]$Arch = 'AMD64') {
    $env:CNMPLAYER_VERSION = $null
    $env:CNMPLAYER_INSTALL_DIR = $null
    $env:LOCALAPPDATA = Join-Path $Root 'LocalAppData'
    New-Item -ItemType Directory -Force -Path $env:LOCALAPPDATA | Out-Null
    $script:Fixtures = Join-Path $Root 'fixtures'
    New-Item -ItemType Directory -Force -Path $script:Fixtures | Out-Null
    $script:Uris = New-Object System.Collections.ArrayList
    $script:Platform = [pscustomobject]@{ IsWindows = $true; Proc = $Arch; Wow = $null; Os = $Arch }
    $script:Latest = 'v9.9.9'
}
function Add-Release {
    param([string]$Tag, [string]$Arch, [hashtable]$Payload, [string]$Hash, [switch]$NoSums, [switch]$Duplicate, [switch]$CaseVariant, [switch]$NoArchive)
    if (-not $Payload) {
        $Payload = @{
            'cnmplayer.exe' = "binary $Tag $Arch`n"
            'LICENSE' = 'license text'
            'THIRD_PARTY_NOTICES.md' = 'notices text'
        }
    }
    $dir = Join-Path $script:Fixtures $Tag
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $name = "CNMPlayer_${Tag}_windows_${Arch}.zip"
    $zip = Join-Path $dir $name
    if (-not $NoArchive) {
        $src = Join-Path $dir ('src-' + [Guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $src | Out-Null
        foreach ($key in $Payload.Keys) { [System.IO.File]::WriteAllText((Join-Path $src $key), [string]$Payload[$key], (New-Object System.Text.UTF8Encoding($false))) }
        [System.IO.Compression.ZipFile]::CreateFromDirectory($src, $zip)
        Remove-Item -LiteralPath $src -Recurse -Force
    }
    if ([string]::IsNullOrWhiteSpace($Hash)) { $Hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant() }
    $listed = $name
    if ($NoSums) { $listed = 'CNMPlayer_other_windows_amd64.zip' }
    if ($CaseVariant) { $listed = $name.ToLowerInvariant() }
    $lines = @($Hash + '  ' + $listed)
    if ($Duplicate) { $lines += ($Hash + '  ' + $name) }
    [System.IO.File]::WriteAllText((Join-Path $dir 'SHA256SUMS'), (($lines -join "`n") + "`n"), (New-Object System.Text.UTF8Encoding($false)))
    $zip
}
function Get-Hash($Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }
function Get-Marker($Dir) { Get-Content -LiteralPath (Join-Path $Dir '.cnmplayer-install.json') -Raw | ConvertFrom-Json }
function Write-Marker($Dir) {
    $files = [ordered]@{}
    foreach ($name in 'cnmplayer.exe', 'LICENSE', 'THIRD_PARTY_NOTICES.md') { $files[$name] = '0' * 64 }
    $marker = [ordered]@{ schemaVersion = 1; version = 'v0.0.1'; architecture = 'amd64'; files = $files }
    [System.IO.File]::WriteAllText((Join-Path $Dir '.cnmplayer-install.json'), ($marker | ConvertTo-Json -Depth 4), (New-Object System.Text.UTF8Encoding($false)))
}

Test-Case 'latest tag installs amd64 with notices and appends the directory to both PATHs' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $dir = Join-Path $root 'install'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $path = $env:PATH
    $result = Invoke-CNMPlayerInstaller
    Assert-Equal 'v9.9.9' $result.Version 'version'
    Assert-Equal 'amd64' $result.Architecture 'architecture'
    Assert-Equal 'cnmplayer' $result.StartCommand 'normal launch command'
    Assert-Equal ([System.IO.Path]::GetFullPath($dir)) $result.InstallDir 'install dir'
    Assert-Equal ($path.TrimEnd([IO.Path]::PathSeparator) + [IO.Path]::PathSeparator + $dir) $env:PATH 'current PATH'
    Assert-Equal $dir $script:UserPath 'user PATH contains no machine entries'
    Assert-Equal 4 @(Get-ChildItem -LiteralPath $dir -Force).Count 'three files plus marker'
    Assert-Contains ([System.IO.File]::ReadAllText((Join-Path $dir 'cnmplayer.exe'))) 'binary v9.9.9 amd64' 'binary payload'
    Assert-Equal 'license text' ([System.IO.File]::ReadAllText((Join-Path $dir 'LICENSE'))) 'license payload'
    $marker = Get-Marker $dir
    Assert-Equal 'v9.9.9' $marker.version 'marker version'
    Assert-Equal (Get-Hash (Join-Path $dir 'cnmplayer.exe')) $marker.files.PSObject.Properties['cnmplayer.exe'].Value 'marker hash'
    $uris = $script:Uris -join "`n"
    Assert-Contains $uris 'releases/latest' 'latest lookup'
    Assert-Contains $uris 'releases/download/v9.9.9/SHA256SUMS' 'checksums URL'
    Assert-Contains $uris 'releases/download/v9.9.9/CNMPlayer_v9.9.9_windows_amd64.zip' 'archive URL'
}

function Assert-DirectLaunch($Result) {
    $statements = [scriptblock]::Create($Result.StartCommand).Ast.EndBlock.Statements
    Assert-Equal 1 $statements.Count 'single launch statement'
    Assert-Equal 1 $statements[0].PipelineElements.Count 'single launch command'
    $command = $statements[0].PipelineElements[0]
    Assert-Equal 'Ampersand' $command.InvocationOperator 'call operator'
    Assert-Equal 1 $command.CommandElements.Count 'no extra launch arguments'
    Assert-Equal $Result.BinaryPath $command.CommandElements[0].Value 'literal executable path'
}

Test-Case 'a session PATH failure after upgrade still registers the user PATH' {
    param($root)
    Init $root
    $dir = Join-Path $root "player's folder"
    $env:CNMPLAYER_INSTALL_DIR = $dir
    Add-Release 'v1.2.3' 'amd64' | Out-Null
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $env:CNMPLAYER_VERSION = 'v1.2.3'
    Invoke-CNMPlayerInstaller | Out-Null
    $env:CNMPLAYER_VERSION = $null
    $env:PATH = $savedPath
    $script:UserPath = ''
    function Add-PathDirectory($Current, $Directory) { throw 'invalid session entry' }
    function Update-UserPath($Directory) { $script:UserPath = $Directory }
    $WarningPreference = 'Stop'
    $warnings = Join-Path $root 'warnings.txt'
    $result = Invoke-CNMPlayerInstaller 3> $warnings
    Assert-Contains (Get-Content -Raw -LiteralPath $warnings) 'invalid session entry' 'session warning'
    Assert-Equal $savedPath $env:PATH 'failed session PATH unchanged'
    Assert-Equal $dir $script:UserPath 'independent user registration'
    Assert-Equal 'v9.9.9' (Get-Marker $dir).version 'upgrade committed'
    Assert-Contains ([IO.File]::ReadAllText($result.BinaryPath)) 'binary v9.9.9 amd64' 'new binary'
    Assert-DirectLaunch $result
}

Test-Case 'a user PATH failure keeps the new session entry and gives a direct command' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $env:CNMPLAYER_INSTALL_DIR = Join-Path $root 'install'
    function Update-UserPath($Directory) { throw 'user PATH denied' }
    $warnings = Join-Path $root 'warnings.txt'
    $result = Invoke-CNMPlayerInstaller 3> $warnings
    Assert-Contains (Get-Content -Raw -LiteralPath $warnings) 'user PATH denied' 'user warning'
    Assert-Contains $env:PATH $result.InstallDir 'session registration retained'
    Assert-True (Test-Path -LiteralPath $result.BinaryPath) 'executable installed'
    Assert-DirectLaunch $result
}

Test-Case 'both PATH updates can fail without losing the command for a smart-quoted path' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $env:CNMPLAYER_INSTALL_DIR = Join-Path $root ('O' + [char]0x2019 + 'Brien Player')
    function Add-PathDirectory { throw 'session-denied' }
    function Update-UserPath { throw 'user-denied' }
    $WarningPreference = 'Stop'
    $warnings = Join-Path $root 'warnings.txt'
    $result = Invoke-CNMPlayerInstaller 3> $warnings
    $messages = Get-Content -Raw -LiteralPath $warnings
    Assert-Contains $messages 'session-denied' 'session warning'
    Assert-Contains $messages 'user-denied' 'user warning'
    Assert-Equal $savedPath $env:PATH 'unchanged session PATH'
    Assert-True (Test-Path -LiteralPath $result.BinaryPath) 'executable installed'
    Assert-DirectLaunch $result
}

Test-Case 'quoted, expanded, case-insensitive path entries are preserved without duplication' {
    param($root)
    Init $root
    $dir = Join-Path $env:LOCALAPPDATA 'CNMPlayer Space'
    $entry = '"%LOCALAPPDATA%/cnmplayer space/"'
    $script:UserPath = $entry
    $env:PATH = $dir.ToUpperInvariant() + [IO.Path]::DirectorySeparatorChar
    $current = $env:PATH
    Assert-True (Register-InstallDirectory $dir) 'both PATH updates succeeded'
    Assert-Equal $entry $script:UserPath 'raw expandable user PATH'
    Assert-Equal $current $env:PATH 'current PATH'
    $script:UserPath = 'prior' + [IO.Path]::PathSeparator
    Assert-True (Register-InstallDirectory $dir) 'both PATH updates succeeded'
    Assert-Equal ('prior' + [IO.Path]::PathSeparator + $dir) $script:UserPath 'trailing separator reused'
}

Test-Case 'hosted installer errors do not exit or change the caller or PATH' {
    param($root)
    Init $root
    $env:CNMPLAYER_VERSION = 'invalid-tag'
    $env:CNMPLAYER_INSTALL_DIR = Join-Path $root 'never-installed'
    $saved = $env:PATH
    $ErrorActionPreference = 'Continue'
    $cnmRepo = 'caller'
    $before = ${function:Get-PlatformSnapshot}
    $failed = $false
    try { [IO.File]::ReadAllText($installScriptPath) | Invoke-Expression }
    catch {
        Assert-True ($_.Exception.Message -match 'Invalid release tag|Unsupported OS|Unsupported architecture') 'installer ran'
        $failed = $true
    }
    Assert-True $failed 'invalid install must fail'
    Assert-Equal 'Continue' $ErrorActionPreference 'caller preference'
    Assert-Equal 'caller' $cnmRepo 'caller variable'
    Assert-True ($before -eq ${function:Get-PlatformSnapshot}) 'caller function'
    Assert-Equal $saved $env:PATH 'current PATH not touched on failure'
    Assert-True (-not (Test-Path -LiteralPath $env:CNMPLAYER_INSTALL_DIR)) 'no installation created'
}

Test-Case 'invalid latest metadata cannot select release assets' {
    param($root)
    Init $root
    $script:Latest = "v1.2.3`n"
    Assert-Throws { Invoke-CNMPlayerInstaller } 'Invalid release tag' 'malformed latest'
    Assert-Equal 1 $script:Uris.Count 'no assets downloaded'
}

Test-Case 'a path separator in the target cannot insert extra PATH entries' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $env:CNMPLAYER_INSTALL_DIR = Join-Path $root ('one' + [IO.Path]::PathSeparator + 'two')
    $result = Invoke-CNMPlayerInstaller
    Assert-True (Test-Path -LiteralPath $result.BinaryPath) 'valid directory still installs'
    Assert-Equal $savedPath $env:PATH 'no split process entry'
    Assert-Equal '' $script:UserPath 'no split user entry'
    Assert-DirectLaunch $result
}

Test-Case 'release redirects cannot downgrade to HTTP' {
    param($root)
    Init $root
    function Get-ReleaseResponse([uri]$Uri) {
        [void]$script:Uris.Add($Uri.AbsoluteUri)
        $response = [pscustomobject]@{ StatusCode = 302; Headers = @{ Location = 'http://example.invalid/archive.zip' } }
        $response | Add-Member ScriptMethod Dispose {}
        return $response
    }
    $dest = Join-Path $root 'archive.zip'
    Assert-Throws { Save-ReleaseAsset 'https://example.invalid/archive.zip' $dest } 'non-HTTPS' 'insecure redirect'
    Assert-Equal 1 $script:Uris.Count 'insecure location never contacted'
    Assert-True (-not (Test-Path -LiteralPath $dest)) 'no archive written'
}

Test-Case 'pinned tag skips latest and installs aarch64' {
    param($root)
    Init $root 'AMD64'
    $script:Platform = [pscustomobject]@{ IsWindows = $true; Proc = 'AMD64'; Wow = 'ARM64'; Os = 'Arm64' }
    Add-Release 'v1.2.3' 'aarch64' | Out-Null
    $dir = Join-Path $root 'install'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $env:CNMPLAYER_VERSION = 'v1.2.3'
    $result = Invoke-CNMPlayerInstaller
    Assert-Equal 'v1.2.3' $result.Version 'version'
    Assert-Equal 'aarch64' $result.Architecture 'native OS arch wins over emulated process arch'
    $uris = $script:Uris -join "`n"
    Assert-True ($uris -notmatch '/releases/latest') 'latest API must not be queried for a pinned tag'
    Assert-Contains $uris 'releases/download/v1.2.3/CNMPlayer_v1.2.3_windows_aarch64.zip' 'aarch64 archive URL'
    Assert-Contains ([System.IO.File]::ReadAllText((Join-Path $dir 'cnmplayer.exe'))) 'binary v1.2.3 aarch64' 'binary payload'
}

Test-Case 'default install directory is LOCALAPPDATA\Programs\CNMPlayer' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $result = Invoke-CNMPlayerInstaller
    $expected = [System.IO.Path]::GetFullPath((Join-Path (Join-Path $env:LOCALAPPDATA 'Programs') 'CNMPlayer'))
    Assert-Equal $expected $result.InstallDir 'default install dir'
    Assert-True (Test-Path -LiteralPath (Join-Path $expected 'cnmplayer.exe')) 'binary in default dir'
}

Test-Case 'install directory containing spaces works' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $dir = Join-Path (Join-Path $root 'Program Files') 'CNMPlayer Test'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $result = Invoke-CNMPlayerInstaller
    Assert-Equal ([System.IO.Path]::GetFullPath($dir)) $result.InstallDir 'spaced install dir'
    Assert-True (Test-Path -LiteralPath (Join-Path $dir 'cnmplayer.exe')) 'binary in spaced dir'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $root 'CNMPlayer Test'))) 'path must not be split'
}

Test-Case 'relative install directory follows PowerShell rather than the process' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $location = Join-Path $root 'shell location'
    $process = Join-Path $root 'process location'
    New-Item -ItemType Directory -Path $location, $process | Out-Null
    $saved = [System.Environment]::CurrentDirectory
    Push-Location -LiteralPath $location
    try {
        [System.Environment]::CurrentDirectory = $process
        $env:CNMPLAYER_INSTALL_DIR = './new folder/../player files'
        $expected = Join-Path $location 'player files'
        $wrong = Join-Path $process 'player files'
        $result = Invoke-CNMPlayerInstaller
        Assert-Equal $expected $result.InstallDir 'PowerShell-relative destination'
        Assert-True (Test-Path -LiteralPath (Join-Path $expected 'cnmplayer.exe')) 'installed at shell location'
        Assert-True (-not (Test-Path -LiteralPath $wrong)) 'process directory untouched'
        [System.IO.File]::WriteAllText($result.BinaryPath, 'user edit')
        $script:Uris.Clear()
        Assert-Throws { Invoke-CNMPlayerInstaller } 'modified' 'ownership checked at shell location'
        Assert-Equal 0 $script:Uris.Count 'refused before download'
        Assert-Equal 'user edit' ([System.IO.File]::ReadAllText($result.BinaryPath)) 'user edit preserved'
        Assert-True (-not (Test-Path -LiteralPath $wrong)) 'no fallback to process directory'
    }
    finally {
        Pop-Location
        [System.Environment]::CurrentDirectory = $saved
    }
}

Test-Case 'non-filesystem install targets are refused before download' {
    param($root)
    Init $root
    $env:CNMPLAYER_INSTALL_DIR = 'Env:\CNMPLAYER_INSTALL_DIR'
    Assert-Throws { Invoke-CNMPlayerInstaller } 'Invalid CNMPLAYER_INSTALL_DIR' 'non-filesystem provider'
    Assert-Equal 0 $script:Uris.Count 'no download attempted'
}

Test-Case 'reinstall upgrades in place through the same command' {
    param($root)
    Init $root
    Add-Release 'v1.2.3' 'amd64' | Out-Null
    Add-Release 'v1.3.0' 'amd64' | Out-Null
    $dir = Join-Path $root 'install'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $env:CNMPLAYER_VERSION = 'v1.2.3'
    $first = Invoke-CNMPlayerInstaller
    Assert-True (-not $first.Reinstalled) 'first install is not a reinstall'
    $env:CNMPLAYER_VERSION = 'v1.3.0'
    $second = Invoke-CNMPlayerInstaller
    Assert-True $second.Reinstalled 'second install is a reinstall'
    Assert-Equal 'v1.3.0' $second.Version 'upgraded version'
    Assert-Equal $dir $script:UserPath 'user PATH not duplicated on upgrade'
    Assert-Equal 1 @($env:PATH.Split([IO.Path]::PathSeparator) | Where-Object { $_ -ieq $dir }).Count 'process PATH not duplicated'
    Assert-Equal 'v1.3.0' (Get-Marker $dir).version 'marker upgraded'
    Assert-Contains ([System.IO.File]::ReadAllText((Join-Path $dir 'cnmplayer.exe'))) 'binary v1.3.0 amd64' 'upgraded binary'
}

Test-Case 'backup cleanup failure warns but still registers the upgrade under Stop' {
    param($root)
    Init $root
    Add-Release 'v1.2.3' 'amd64' | Out-Null
    Add-Release 'v1.3.0' 'amd64' | Out-Null
    $dir = Join-Path $root 'install'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $env:CNMPLAYER_VERSION = 'v1.2.3'
    Invoke-CNMPlayerInstaller | Out-Null

    # A late file keeps the validated backup nonempty on both Windows and Unix.
    $originalState = ${function:Get-InstallState}
    function Get-InstallState($Directory) {
        & $originalState $Directory
        if ((Split-Path -Leaf $Directory) -like '.cnmplayer-backup-*') {
            [IO.File]::WriteAllText((Join-Path $Directory 'note.txt'), 'keep')
        }
    }
    $env:PATH = $savedPath
    $script:UserPath = ''
    $env:CNMPLAYER_VERSION = 'v1.3.0'
    $WarningPreference = 'Stop'
    # Inspect the original warning, not a file formatted to the host's output width.
    $records = @(Invoke-CNMPlayerInstaller 3>&1)
    $warnings = @($records | Where-Object { $_ -is [System.Management.Automation.WarningRecord] })
    $result = $records | Where-Object { $_ -isnot [System.Management.Automation.WarningRecord] }
    $backup = Get-ChildItem -LiteralPath $root -Force -Directory -Filter '.cnmplayer-backup-*'
    Assert-Equal 'keep' ([IO.File]::ReadAllText((Join-Path $backup.FullName 'note.txt'))) 'foreign file preserved'
    Assert-Equal 1 $warnings.Count 'one backup cleanup warning'
    Assert-Contains $warnings[0].Message $backup.FullName 'warning identifies backup'
    Assert-Equal 'v1.3.0' (Get-Marker $dir).version 'new version active'
    Assert-Equal 'cnmplayer' $result.StartCommand 'launch command returned'
    Assert-Contains $env:PATH $dir 'session PATH registered'
    Assert-Equal $dir $script:UserPath 'user PATH registered'
}

Test-Case 'checksum mismatch preserves the previous install' {
    param($root)
    Init $root
    Add-Release 'v1.2.3' 'amd64' | Out-Null
    $dir = Join-Path $root 'install'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $env:CNMPLAYER_VERSION = 'v1.2.3'
    Invoke-CNMPlayerInstaller | Out-Null
    $before = Get-Hash (Join-Path $dir 'cnmplayer.exe')
    $env:PATH = $savedPath
    $script:UserPath = 'prior'
    Add-Release 'v1.3.0' 'amd64' -Hash ('0' * 64) | Out-Null
    $env:CNMPLAYER_VERSION = 'v1.3.0'
    Assert-Throws { Invoke-CNMPlayerInstaller } 'Checksum mismatch' 'checksum failure'
    Assert-Equal 'prior' $script:UserPath 'failed install leaves user PATH alone'
    Assert-Equal $savedPath $env:PATH 'failed install leaves process PATH alone'
    Assert-Equal $before (Get-Hash (Join-Path $dir 'cnmplayer.exe')) 'binary preserved'
    Assert-Equal 'v1.2.3' (Get-Marker $dir).version 'marker preserved'
}

Test-Case 'missing required archive entry preserves the previous install' {
    param($root)
    Init $root
    Add-Release 'v1.2.3' 'amd64' | Out-Null
    $dir = Join-Path $root 'install'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $env:CNMPLAYER_VERSION = 'v1.2.3'
    Invoke-CNMPlayerInstaller | Out-Null
    $before = Get-Hash (Join-Path $dir 'cnmplayer.exe')
    Add-Release 'v1.4.0' 'amd64' -Payload @{ 'cnmplayer.exe' = 'new binary'; 'LICENSE' = 'new license' } | Out-Null
    $env:CNMPLAYER_VERSION = 'v1.4.0'
    Assert-Throws { Invoke-CNMPlayerInstaller } 'must contain exactly' 'missing entry'
    Assert-Equal $before (Get-Hash (Join-Path $dir 'cnmplayer.exe')) 'binary preserved'
    Assert-Equal 'notices text' ([System.IO.File]::ReadAllText((Join-Path $dir 'THIRD_PARTY_NOTICES.md'))) 'notice preserved'
}

Test-Case 'SHA256SUMS must have exactly one exact-case entry before downloading the archive' {
    param($root)
    Init $root
    Add-Release 'v1.2.3' 'amd64' | Out-Null
    $dir = Join-Path $root 'install'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $env:CNMPLAYER_VERSION = 'v1.2.3'
    Invoke-CNMPlayerInstaller | Out-Null
    $before = Get-Hash (Join-Path $dir 'cnmplayer.exe')

    Add-Release 'v1.5.0' 'amd64' -NoSums | Out-Null
    $env:CNMPLAYER_VERSION = 'v1.5.0'
    Assert-Throws { Invoke-CNMPlayerInstaller } 'exactly one entry' 'missing sums entry'

    Add-Release 'v1.6.0' 'amd64' -Duplicate | Out-Null
    $env:CNMPLAYER_VERSION = 'v1.6.0'
    Assert-Throws { Invoke-CNMPlayerInstaller } 'exactly one entry' 'duplicate sums entry'

    Add-Release 'v1.7.0' 'amd64' -CaseVariant | Out-Null
    $env:CNMPLAYER_VERSION = 'v1.7.0'
    Assert-Throws { Invoke-CNMPlayerInstaller } 'exactly one entry' 'case-variant sums entry'

    $uris = $script:Uris -join "`n"
    Assert-True ($uris -notmatch 'CNMPlayer_v1\.[567]\.0_windows_amd64\.zip') 'archive must not be downloaded without an exact checksum entry'
    Assert-Equal $before (Get-Hash (Join-Path $dir 'cnmplayer.exe')) 'binary preserved'
}

Test-Case 'malformed checksum rows cannot hide next to a valid row for the same file' {
    param($root)
    Init $root
    $env:CNMPLAYER_INSTALL_DIR = Join-Path $root 'install'
    $env:CNMPLAYER_VERSION = 'v1.2.3'
    Add-Release 'v1.2.3' 'amd64' | Out-Null
    $previous = Invoke-CNMPlayerInstaller
    $before = Get-Hash $previous.BinaryPath
    $env:CNMPLAYER_VERSION = 'v1.8.0'
    $zip = Add-Release 'v1.8.0' 'amd64'
    $name = [IO.Path]::GetFileName($zip)
    $sums = Join-Path ([IO.Path]::GetDirectoryName($zip)) 'SHA256SUMS'
    $valid = (Get-Hash $zip).ToUpperInvariant() + "`t*$name"
    foreach ($bad in @("bad  $name", "short`t*$name", "$valid extra", "  $name", (('g' * 64) + "  $name"))) {
        foreach ($text in @("$bad`n$valid", "$valid`n$bad", $bad)) {
            [IO.File]::WriteAllText($sums, $text)
            $script:Uris.Clear()
            Assert-Throws { Invoke-CNMPlayerInstaller } 'SHA256SUMS' 'invalid or duplicated checksum'
            Assert-Equal 1 $script:Uris.Count 'no archive download'
            Assert-Equal $before (Get-Hash $previous.BinaryPath) 'prior binary preserved'
            Assert-Equal 'v1.2.3' (Get-Marker $previous.InstallDir).version 'prior marker preserved'
        }
    }
    [IO.File]::WriteAllText($sums, "bad  $name.other`n$valid`n")
    Assert-Equal 'v1.8.0' (Invoke-CNMPlayerInstaller).Version 'only the exact file name counts'
}

Test-Case 'unowned files and mixed directories are refused without modification' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null

    $unowned = Join-Path $root 'unowned'
    New-Item -ItemType Directory -Path $unowned | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $unowned 'cnmplayer.exe'), 'USER BINARY', (New-Object System.Text.UTF8Encoding($false)))
    $env:CNMPLAYER_INSTALL_DIR = $unowned
    Assert-Throws { Invoke-CNMPlayerInstaller } 'no CNMPlayer install marker' 'unowned binary'
    Assert-Equal 'USER BINARY' ([System.IO.File]::ReadAllText((Join-Path $unowned 'cnmplayer.exe'))) 'unowned binary preserved'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $unowned 'LICENSE'))) 'no partial install'

    $bare = Join-Path $root 'bare-marker'
    New-Item -ItemType Directory -Path $bare | Out-Null
    Write-Marker $bare
    $env:CNMPLAYER_INSTALL_DIR = $bare
    Assert-Throws { Invoke-CNMPlayerInstaller } 'file is missing' 'marker without files'
    Assert-True (Test-Path -LiteralPath (Join-Path $bare '.cnmplayer-install.json')) 'marker preserved'

    $mixed = Join-Path $root 'mixed'
    $env:CNMPLAYER_INSTALL_DIR = $mixed
    Invoke-CNMPlayerInstaller | Out-Null
    $before = Get-Hash (Join-Path $mixed 'cnmplayer.exe')
    [System.IO.File]::WriteAllText((Join-Path $mixed 'notes.txt'), 'USER NOTES', (New-Object System.Text.UTF8Encoding($false)))
    Add-Release 'v9.9.8' 'amd64' | Out-Null
    $env:CNMPLAYER_VERSION = 'v9.9.8'
    Assert-Throws { Invoke-CNMPlayerInstaller } 'unrelated item' 'mixed directory'
    Assert-Equal 'USER NOTES' ([System.IO.File]::ReadAllText((Join-Path $mixed 'notes.txt'))) 'unknown file preserved'
    Assert-Equal $before (Get-Hash (Join-Path $mixed 'cnmplayer.exe')) 'owned binary preserved'
    Assert-Equal 'v9.9.9' (Get-Marker $mixed).version 'owned marker preserved'
}

Test-Case 'non-regular binary, non-directory install path and unsupported platforms fail closed' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null

    $dirAtBinary = Join-Path $root 'dir-at-binary'
    New-Item -ItemType Directory -Path $dirAtBinary | Out-Null
    Write-Marker $dirAtBinary
    New-Item -ItemType Directory -Path (Join-Path $dirAtBinary 'cnmplayer.exe') | Out-Null
    $env:CNMPLAYER_INSTALL_DIR = $dirAtBinary
    Assert-Throws { Invoke-CNMPlayerInstaller } 'not a regular file' 'directory at binary path'
    Assert-True (Test-Path -LiteralPath (Join-Path $dirAtBinary 'cnmplayer.exe') -PathType Container) 'directory preserved'

    $filePath = Join-Path $root 'install-file'
    [System.IO.File]::WriteAllText($filePath, 'NOT A DIRECTORY', (New-Object System.Text.UTF8Encoding($false)))
    $env:CNMPLAYER_INSTALL_DIR = $filePath
    Assert-Throws { Invoke-CNMPlayerInstaller } 'must be a real directory' 'file at install path'
    Assert-Equal 'NOT A DIRECTORY' ([System.IO.File]::ReadAllText($filePath)) 'file preserved'

    $script:Platform = [pscustomobject]@{ IsWindows = $false; Proc = 'AMD64'; Wow = $null; Os = 'X64' }
    $env:CNMPLAYER_INSTALL_DIR = Join-Path $root 'never'
    Assert-Throws { Invoke-CNMPlayerInstaller } 'Unsupported OS' 'non-Windows'
    Assert-Equal 0 $script:Uris.Count 'no download attempted'

    $script:Platform = [pscustomobject]@{ IsWindows = $true; Proc = 'riscv64'; Wow = $null; Os = 'RiscV64' }
    Assert-Throws { Invoke-CNMPlayerInstaller } 'Unsupported architecture' 'unknown architecture'
    Assert-Equal 0 $script:Uris.Count 'no download attempted'
}

Test-Case 'release tags must be exactly vMAJOR.MINOR.PATCH' {
    param($root)
    Init $root
    $env:CNMPLAYER_INSTALL_DIR = Join-Path $root 'install'
    foreach ($tag in '1.2.3', 'v1.2', 'v1.2.3-rc.1', 'v1.2.3+build') {
        $env:CNMPLAYER_VERSION = $tag
        Assert-Throws { Invoke-CNMPlayerInstaller } 'Invalid release tag' "tag '$tag'"
    }
    Assert-Equal 0 $script:Uris.Count 'no download attempted'
}

Test-Case 'failure to switch directories restores the previous verified installation' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $install = Join-Path $root 'install'
    New-Item -ItemType Directory -Path $install | Out-Null
    $env:CNMPLAYER_INSTALL_DIR = $install + [System.IO.Path]::DirectorySeparatorChar
    $result = Invoke-CNMPlayerInstaller
    Assert-Equal $install $result.InstallDir 'normalized directory'
    $before = Get-Hash $result.BinaryPath
    Assert-Throws { Move-InstallTree (Join-Path $root 'missing-payload') $install $root $true } 'previous installation was left in place' 'switch failure'
    Assert-Equal $before (Get-Hash $result.BinaryPath) 'previous executable restored'
    Assert-Equal 'v9.9.9' (Get-Marker $install).version 'previous marker restored'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $root -Force | Where-Object { $_.Name -like '.cnmplayer-backup-*' }).Count 'backup restored'
    [System.IO.File]::WriteAllText($result.BinaryPath, 'locally modified')
    Assert-Throws { Invoke-CNMPlayerInstaller } 'modified' 'preserve modified binary'
    Assert-Equal 'locally modified' ([System.IO.File]::ReadAllText($result.BinaryPath)) 'not overwritten'
}

Test-Case 'missing release archive leaves no install or staging directory' {
    param($root)
    Init $root
    Add-Release 'v1.8.0' 'amd64' -NoArchive -Hash ('0' * 64) | Out-Null
    $dir = Join-Path $root 'install'
    $env:CNMPLAYER_INSTALL_DIR = $dir
    $env:CNMPLAYER_VERSION = 'v1.8.0'
    Assert-Throws { Invoke-CNMPlayerInstaller } '404' 'missing archive'
    Assert-True (-not (Test-Path -LiteralPath $dir)) 'no install directory'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $root -Force | Where-Object { $_.Name -like '.cnmplayer-stage-*' }).Count 'staging cleaned up'
}

Test-Case 'installation accepts Enter but not missing input, refusal or an invalid answer' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $env:CNMPLAYER_FONT = $null
    $font = Join-Path $script:Fixtures 'font.ttf'
    [IO.File]::WriteAllText($font, 'fixture font')
    $cnmFontHash = Get-Hash $font
    $dest = Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Fonts\JetBrainsMonoNerdFontMono-Regular.ttf'
    $answers = [Collections.Queue]::new()
    foreach ($answer in $null, 'no', 'bad', '') { $answers.Enqueue($answer) }
    function Read-FontAnswer { $answers.Dequeue() }
    function Get-CompatibleFont { return $null }
    function Register-UserFont($Path) { $script:RegisteredFont = $Path }
    function Enable-UserFont($Path) { $script:EnabledFont = $Path }
    foreach ($expected in 3, 2, 1, 0) {
        $result = Invoke-CNMPlayerInstaller
        Assert-Equal $expected $answers.Count 'asked once'
        Assert-Equal 'cnmplayer' $result.StartCommand 'launch command intact'
        Assert-Equal ($expected -eq 0) (Test-Path -LiteralPath $dest) 'font requires consent'
    }
    Assert-Equal $dest $script:RegisteredFont 'registered for current user'
    Assert-Equal $dest $script:EnabledFont 'activated for the current session'
    Assert-Equal $cnmFontHash (Get-Hash $dest) 'installed font verified'
    [IO.File]::WriteAllText($dest, 'other font')
    $env:CNMPLAYER_FONT = 'always'
    $result = Invoke-CNMPlayerInstaller
    Assert-Equal 'other font' ([IO.File]::ReadAllText($dest)) 'existing user font preserved'
    Assert-Equal 1 @($script:Uris -like '*.ttf').Count 'no duplicate download'
    Assert-Equal 4 @(Get-ChildItem -LiteralPath $result.InstallDir -Force).Count 'font outside player uninstall list'
}

Test-Case 'font opt-out, remote, compatible and uncertain hosts never prompt or download' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $calls = New-Object Collections.ArrayList
    function Test-RemoteTerminal { return $condition -eq 'remote' }
    function Get-CompatibleFont {
        [void]$calls.Add($condition)
        if ($condition -eq 'uncertain') { throw 'no font enumeration' }
        return 'FiraCode Nerd Font Mono'
    }
    function Read-FontAnswer { [void]$calls.Add('asked'); 'y' }
    $WarningPreference = 'Stop'
    foreach ($condition in 'disabled', 'remote', 'compatible', 'uncertain') {
        $env:CNMPLAYER_FONT = if ($condition -eq 'disabled') { 'never' } else { 'always' }
        $result = Invoke-CNMPlayerInstaller
        Assert-Equal 'v9.9.9' (Get-Marker $result.InstallDir).version 'player ready'
    }
    Assert-Equal 'compatible,uncertain' ($calls -join ',') 'only probe local fonts when enabled'
    Assert-Equal 0 @($script:Uris -like '*.ttf').Count 'no font transfers'
}

function New-TerminalSettings($Text) {
    $env:WT_SESSION = [guid]::NewGuid().ToString()
    $env:WT_PROFILE_ID = '{12345678-1234-1234-1234-123456789abc}'
    $path = Join-Path $env:LOCALAPPDATA 'Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json'
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
    [IO.File]::WriteAllText($path, $Text, [Text.UTF8Encoding]::new($true))
    return $path
}

Test-Case 'install and apply prompts are independent; only the active profile changes, preserving JSONC and BOM' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $env:CNMPLAYER_FONT = 'auto'
    $font = Join-Path $script:Fixtures 'font.ttf'
    [IO.File]::WriteAllText($font, 'fixture font')
    $cnmFontHash = Get-Hash $font
    $json = @'
{
    // Keep this comment, a trailing comma and another profile with the same face
    "profiles": {"defaults": {"font":{"size":12}}, "list": [
        {"name":"Other", "guid":"{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}", "font":{"face":"Original"}},
        {"guid":"{12345678-1234-1234-1234-123456789abc}","name":"PowerShell", "hidden":false,
         "font": {"weight":"bold", /* active */ "face":"Original", "size":13.5,},},
    ]}, "actions":[{"command":"splitPane"}], "scheme":"https://example.org/}",
}
'@
    $path = New-TerminalSettings $json
    $original = Get-Hash $path
    $answers = [Collections.Queue]::new()
    foreach ($answer in 'Y', '', 'no', 'YES') { $answers.Enqueue($answer) }
    function Read-FontAnswer { $answers.Dequeue() }
    function Get-CompatibleFont { if (Test-Path -LiteralPath $dest) { return $cnmFontName } }
    function Register-UserFont($Path) { $script:RegisteredFont = $Path }
    function Enable-UserFont($Path) { $script:EnabledFont = $Path }
    $dest = Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Fonts\JetBrainsMonoNerdFontMono-Regular.ttf'
    $null = Invoke-CNMPlayerInstaller
    Assert-True (Test-Path -LiteralPath $dest) 'font installed after Y'
    Assert-Equal 2 $answers.Count 'separate application prompt'
    Assert-Equal $original (Get-Hash $path) 'Enter declines the second prompt'
    $env:CNMPLAYER_FONT = 'always'
    $null = Invoke-CNMPlayerInstaller
    Assert-Equal $original (Get-Hash $path) 'always for installation is not consent to apply'
    $null = Invoke-CNMPlayerInstaller
    $null = Invoke-CNMPlayerInstaller
    Assert-Equal 0 $answers.Count 'already configured needs no further answer'
    $backups = @(Get-ChildItem -LiteralPath (Split-Path $path) -Filter '*.bak')
    Assert-Equal 1 $backups.Count 'one backup for one update'
    Assert-Equal $original (Get-Hash $backups[0].FullName) 'byte-exact previous settings'
    $expected = $json.Replace('/* active */ "face":"Original"', '/* active */ "face":"JetBrainsMono Nerd Font Mono"')
    Assert-Equal $expected ([IO.File]::ReadAllText($path)) 'only the selected face changed'
    Assert-Equal 239 ([IO.File]::ReadAllBytes($path)[0]) 'UTF-8 BOM retained'
    Assert-Equal 1 @($script:Uris -like '*.ttf').Count 'no font redownload'
}

Test-Case 'apply adds a missing face without changing inherited settings, sibling profiles or size' {
    param($root)
    Init $root
    $env:CNMPLAYER_APPLY_FONT = 'always'
    foreach ($fields in '', ',"font":{}', ',"font":{"size":10}') {
        $json = '{"profiles":{"defaults":{"font":{"face":"Mono"}},"list":[{"guid":"{12345678-1234-1234-1234-123456789abc}"' + $fields + '},{"name":"Other"}]}}'
        $path = New-TerminalSettings $json
        Assert-True (Set-TerminalFont 'FiraCode Nerd Font Mono') 'applied'
        $profiles = ([IO.File]::ReadAllText($path) | ConvertFrom-Json).profiles
        Assert-Equal 'FiraCode Nerd Font Mono' $profiles.list[0].font.face 'added face'
        Assert-Equal 'Mono' $profiles.defaults.font.face 'unchanged default'
        Assert-True ($null -eq $profiles.list[1].font) 'unchanged sibling'
        if ($fields -match 'size') { Assert-Equal 10 $profiles.list[0].font.size 'preserved size' }
    }
}

Test-Case 'ambiguous, redirected, changed or unsupported profiles are never overwritten' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $env:CNMPLAYER_FONT = 'always'
    $env:CNMPLAYER_APPLY_FONT = 'always'
    function Get-CompatibleFont { 'FiraCode Nerd Font Mono' }
    $active = '{"guid":"{12345678-1234-1234-1234-123456789abc}"}'
    $plain = '{"profiles":{"list":[' + $active + ']}}'
    foreach ($condition in 'missing', 'duplicate', 'broken', 'inherited', 'other', 'disabled', 'remote', 'redirected', 'concurrent') {
        $json = switch ($condition) {
            'missing' { '{"profiles":{"list":[]}}' }
            'duplicate' { '{"profiles":{"list":[' + $active + ',' + $active + ']}}' }
            'broken' { $plain.TrimEnd('}') }
            'inherited' { $plain.Replace('"list":', '"defaults":{"font":{"face":"JetBrainsMono NFM"}},"list":') }
            default { $plain }
        }
        $path = New-TerminalSettings $json
        $env:TERM_PROGRAM = if ($condition -eq 'other') { 'vscode' } else { $null }
        $env:SSH_TTY = if ($condition -eq 'remote') { 'tty' } else { $null }
        $env:CNMPLAYER_APPLY_FONT = if ($condition -eq 'disabled') { 'never' } elseif ($condition -in 'redirected', 'concurrent') { 'auto' } else { 'always' }
        function Read-FontAnswer {
            if ($condition -eq 'concurrent') { [IO.File]::WriteAllText($path, 'edited'); return 'y' }
            return $null
        }
        $result = Invoke-CNMPlayerInstaller
        $expected = if ($condition -eq 'concurrent') { 'edited' } else { $json }
        Assert-Equal $expected ([IO.File]::ReadAllText($path)) $condition
        Assert-Equal 1 @(Get-ChildItem -LiteralPath (Split-Path $path)).Count 'no extra backup or temp files'
        Assert-Equal 'cnmplayer' $result.StartCommand 'player usable'
    }
}

Test-Case 'font download, hash and registration failures leave the player and PATH usable' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $env:CNMPLAYER_FONT = 'always'
    $WarningPreference = 'Stop'
    function Get-CompatibleFont { return $null }
    function Register-UserFont { throw 'registration denied' }
    $font = Join-Path $script:Fixtures 'font.ttf'
    foreach ($message in '404', 'checksum mismatch', 'registration denied') {
        if ($message -eq 'checksum mismatch') { [IO.File]::WriteAllText($font, 'fixture font') }
        if ($message -eq 'registration denied') { $cnmFontHash = Get-Hash $font }
        $records = @(Invoke-CNMPlayerInstaller 3>&1)
        $warnings = @($records | Where-Object { $_ -is [System.Management.Automation.WarningRecord] })
        $result = $records | Where-Object { $_ -isnot [System.Management.Automation.WarningRecord] }
        Assert-Contains $warnings[0].Message $message 'specific font warning'
        Assert-Equal 'cnmplayer' $result.StartCommand 'launch command'
        Assert-Equal $result.InstallDir $script:UserPath 'PATH still registered'
        Assert-Equal 'v9.9.9' (Get-Marker $result.InstallDir).version 'installed player usable'
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $env:LOCALAPPDATA -Filter '*.ttf' -Recurse -Force).Count 'no partial font'
    }
}

Test-Case 'redirected progress is ordered and does not leak into installer results' {
    param($root)
    Init $root
    Add-Release 'v9.9.9' 'amd64' | Out-Null
    $cnmLive = $false
    $records = @(Invoke-CNMPlayerInstaller 6>&1)
    $log = @($records | Where-Object { $_ -is [Management.Automation.InformationRecord] }) -join '|'
    $result = @($records | Where-Object { $_ -isnot [Management.Automation.InformationRecord] })
    Assert-Equal 1 $result.Count 'single result object'
    Assert-Equal 'cnmplayer' $result[0].StartCommand 'preserved launch command'
    Assert-Equal '123456' (([regex]::Matches($log, '\[(\d)/6\]') | ForEach-Object { $_.Groups[1].Value }) -join '') 'each phase logged once'
    Assert-True (-not $log.Contains('100%')) 'no redraws in redirected output'
}

Test-Case 'download meter counts real bytes and never invents a total or completes a truncated file' {
    param($root)
    $buffer = [byte[]]::new(131072)
    $buffer[65536] = 42
    $saved = [Console]::Error
    try {
        foreach ($total in 131072, -1, 262144) {
            $log = [IO.StringWriter]::new()
            [Console]::SetError($log)
            $source = [IO.MemoryStream]::new($buffer)
            $dest = [IO.MemoryStream]::new()
            try {
                if ($total -gt $buffer.Length) {
                    Assert-Throws { Copy-Download $source $dest $total } 'Incomplete download' 'short response'
                    Assert-True (-not $log.ToString().Contains('100%')) 'no false completion'
                }
                else {
                    Copy-Download $source $dest $total
                    Assert-Equal $buffer.Length $dest.Length 'all bytes written'
                    Assert-Equal 42 $dest.GetBuffer()[65536] 'second block retained'
                    if ($total -gt 0) {
                        Assert-Contains $log.ToString() '[==========----------]  50%' 'halfway bar'
                        Assert-Contains $log.ToString() '100%' 'download complete'
                    }
                    else {
                        Assert-Contains $log.ToString() '131072 bytes' 'unknown size byte count'
                        Assert-True (-not $log.ToString().Contains('%')) 'unknown size has no percentage'
                    }
                }
            }
            finally { $source.Dispose(); $dest.Dispose(); $log.Dispose() }
        }
    }
    finally { [Console]::SetError($saved) }
}

function Test-NativeArchive {
    $archive = $env:CNMPLAYER_TEST_ARCHIVE
    $binary = $env:CNMPLAYER_TEST_BINARY
    if ([string]::IsNullOrWhiteSpace($archive) -or [string]::IsNullOrWhiteSpace($binary)) {
        throw 'Set both CNMPLAYER_TEST_ARCHIVE and CNMPLAYER_TEST_BINARY, or neither.'
    }
    if (-not [System.IO.Path]::IsPathRooted($archive) -or -not (Test-Path -LiteralPath $archive -PathType Leaf)) {
        throw "CNMPLAYER_TEST_ARCHIVE must be an existing absolute file: $archive"
    }
    if (-not [System.IO.Path]::IsPathRooted($binary) -or -not (Test-Path -LiteralPath $binary -PathType Leaf)) {
        throw "CNMPLAYER_TEST_BINARY must be an existing absolute file: $binary"
    }
    $name = Split-Path -Leaf $archive
    if ($name -cnotmatch '^CNMPlayer_(v[0-9]+\.[0-9]+\.[0-9]+)_windows_(amd64|aarch64)\.zip$') {
        throw "CNMPLAYER_TEST_ARCHIVE must be named CNMPlayer_<tag>_windows_<amd64|aarch64>.zip: $name"
    }
    $tag = $matches[1]
    $arch = $matches[2]

    $root = Join-Path ([System.IO.Path]::GetTempPath()) ('cnmplayer-native-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $root | Out-Null
    $savedVersion = $env:CNMPLAYER_VERSION
    $savedDir = $env:CNMPLAYER_INSTALL_DIR
    try {
        $network = Join-Path $root 'network'
        New-Item -ItemType Directory -Path $network | Out-Null
        $sums = Join-Path $network 'SHA256SUMS'
        [System.IO.File]::WriteAllText($sums, ((Get-Hash $archive) + '  ' + $name + "`n"), (New-Object System.Text.UTF8Encoding($false)))

        $installDir = Join-Path $root 'installed'
        $script:Native = [pscustomobject]@{
            Tag = $tag
            Name = $name
            Archive = [System.IO.Path]::GetFullPath($archive)
            Sums = $sums
        }
        $script:Uris = New-Object System.Collections.ArrayList
        $env:CNMPLAYER_VERSION = $null
        $env:CNMPLAYER_INSTALL_DIR = $installDir

        $script:NativeMode = $true
        $result = Invoke-CNMPlayerInstaller
        $script:NativeMode = $false

        Assert-Equal $tag $result.Version 'tag from archive name'
        Assert-Equal $arch $result.Architecture 'real OS architecture matches archive name'
        Assert-Equal (Get-Hash ([System.IO.Path]::GetFullPath($binary))) (Get-Hash (Join-Path $installDir 'cnmplayer.exe')) 'installed binary matches CNMPLAYER_TEST_BINARY'
        foreach ($notice in 'LICENSE', 'THIRD_PARTY_NOTICES.md') {
            $noticePath = Join-Path $installDir $notice
            Assert-True (Test-Path -LiteralPath $noticePath -PathType Leaf) "$notice present"
            Assert-True ((Get-Item -LiteralPath $noticePath).Length -gt 0) "$notice non-empty"
        }
        Assert-Equal $tag (Get-Marker $installDir).version 'marker version'
        Assert-Equal $arch (Get-Marker $installDir).architecture 'marker architecture'
        Assert-Contains ($script:Uris -join "`n") ('releases/download/' + $tag + '/' + $name) 'archive URL'
    }
    finally {
        $env:CNMPLAYER_VERSION = $savedVersion
        $env:CNMPLAYER_INSTALL_DIR = $savedDir
        $script:NativeMode = $false
        Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if (-not [string]::IsNullOrWhiteSpace($env:CNMPLAYER_TEST_ARCHIVE) -or -not [string]::IsNullOrWhiteSpace($env:CNMPLAYER_TEST_BINARY)) {
    Test-Case 'native release archive acceptance' { Test-NativeArchive }
}

Write-Host ''
Write-Host ("{0} test(s), {1} failure(s)." -f $script:Tests, $script:Failures)
if ($script:Failures -gt 0) { exit 1 }
exit 0

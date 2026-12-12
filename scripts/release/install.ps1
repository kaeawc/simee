# simee's install line for Windows x86_64 (Android devices only), with no administrator (#3672):
#
#   irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1))) -NoSetup
#
# It downloads this host's release zip and its .sha256, refuses a zip whose SHA-256 doesn't match
# before unpacking anything, puts simee.exe, emu.exe and emulator\emu.exe in
# %LOCALAPPDATA%\Programs\simee (the MSI's folder; -Prefix changes it), adds that folder to the
# user PATH (HKCU\Environment, kept REG_EXPAND_SZ, announced to new terminals), then runs
# `simee setup`, which asks before it downloads, accepts a license or elevates. This script does
# none of those.
#
# SIMEE_VERSION pins a release. SIMEE_RELEASE_URL names where the zips are instead of the GitHub
# release: a URL, or a local folder (release.yml's `install` job); it needs a version.
param(
  # The release to install (0.5.1); empty is the latest.
  [string]$Version = $env:SIMEE_VERSION,
  # The folder simee.exe goes in.
  [string]$Prefix = '',
  # Install only; don't run `simee setup`.
  [switch]$NoSetup,
  # Leave the user PATH alone.
  [switch]$NoModifyPath
)
$repo = 'https://github.com/auto-mobile-oss/simee'

function Say([string]$Text) { Write-Host "simee-install: $Text" }
function Fail([string]$Text) { throw "simee-install: error: $Text" }

function Get-Target {
  # $IsWindows is unset in Windows PowerShell 5.1, which runs only on Windows.
  if ($null -ne $IsWindows -and -not $IsWindows) {
    Fail "install.ps1 is for Windows; on macOS and Linux run: curl -fsSL $repo/releases/latest/download/install.sh | sh"
  }
  $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
  switch ($arch.ToString()) {
    'X64' { return 'x86_64-pc-windows-msvc' }
    'Arm64' { Fail "Windows on arm64 has no simee build yet ($repo/issues/3671); the x86_64 zip doesn't run Android guests under emulation" }
    default { Fail "unsupported Windows architecture: $arch (simee builds x86_64)" }
  }
}

# The latest release's version, from where /releases/latest redirects (no API token, no rate limit).
function Get-LatestVersion {
  try {
    $request = [System.Net.WebRequest]::Create("$repo/releases/latest")
    $request.AllowAutoRedirect = $false
    $response = $request.GetResponse()
    $location = $response.Headers['Location']
    $response.Close()
  } catch {
    Fail "couldn't reach $repo/releases/latest; set SIMEE_VERSION to install a given release"
  }
  if ($location -notmatch '/tag/v([^/]+)$') { Fail "couldn't tell the latest release from '$location'; set SIMEE_VERSION" }
  return $Matches[1]
}

function Get-Asset([string]$Base, [string]$Name, [string]$Dest) {
  if (Test-Path -LiteralPath $Base -PathType Container) {
    $src = Join-Path $Base $Name
    if (-not (Test-Path -LiteralPath $src)) { Fail "couldn't download $src" }
    Copy-Item -LiteralPath $src -Destination $Dest
    return
  }
  try {
    Invoke-WebRequest -UseBasicParsing -Uri "$Base/$Name" -OutFile $Dest
  } catch {
    Fail "couldn't download $Base/${Name}: $($_.Exception.Message)"
  }
}

# Prepends $Dir to the user PATH in the registry, keeping it REG_EXPAND_SZ (setting it through
# [Environment] would expand every %VAR% in it), then tells running programs it changed.
function Add-UserPath([string]$Dir) {
  $key = Get-Item -LiteralPath 'HKCU:\Environment'
  $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
  $entries = @($raw -split ';' | Where-Object { $_ -ne '' })
  foreach ($e in $entries) {
    if ([Environment]::ExpandEnvironmentVariables($e).TrimEnd('\') -ieq $Dir.TrimEnd('\')) { return $false }
  }
  $new = (@($Dir) + $entries) -join ';'
  Set-ItemProperty -LiteralPath 'HKCU:\Environment' -Name Path -Value $new -Type ExpandString
  # Setting any user variable through [Environment] broadcasts WM_SETTINGCHANGE, so Explorer and
  # terminals opened from it see the new PATH.
  [Environment]::SetEnvironmentVariable('SIMEE_INSTALL_PATH_CHANGED', '1', 'User')
  [Environment]::SetEnvironmentVariable('SIMEE_INSTALL_PATH_CHANGED', $null, 'User')
  return $true
}

function Install-Simee([string]$Version, [string]$Prefix, [switch]$NoSetup, [switch]$NoModifyPath) {
  # Set here, not at the top: `irm | iex` runs the script in the caller's session.
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue' # Windows PowerShell's progress bar slows downloads tenfold
  if ($PSVersionTable.PSVersion.Major -lt 5) { Fail 'PowerShell 5 or newer is needed' }
  # Windows PowerShell 5.1 can default to TLS 1.0, which GitHub refuses.
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

  $target = Get-Target
  $v = $Version
  if ($v) { $v = $v.TrimStart('v') }
  if (-not $v) {
    if ($env:SIMEE_RELEASE_URL) { Fail 'SIMEE_RELEASE_URL needs SIMEE_VERSION (or -Version)' }
    $v = Get-LatestVersion
  }
  $base = if ($env:SIMEE_RELEASE_URL) { $env:SIMEE_RELEASE_URL } else { "$repo/releases/download/v$v" }
  $dir = if ($Prefix) { $Prefix } else { Join-Path $env:LOCALAPPDATA 'Programs\simee' }
  $dir = [System.IO.Path]::GetFullPath($dir)
  # The MSI owns its folder: files replaced behind it would be "repaired" back or orphaned.
  if (Test-Path -LiteralPath 'HKCU:\Software\simee\Installed') {
    Fail 'simee is installed from the .msi; upgrade it with the newer .msi, or uninstall it first (Settings > Apps)'
  }
  $name = "simee-v$v-$target"

  $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("simee-install-" + [guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    Say "downloading simee $v for $target"
    $zip = Join-Path $tmp "$name.zip"
    Get-Asset -Base $base -Name "$name.zip" -Dest $zip
    Get-Asset -Base $base -Name "$name.zip.sha256" -Dest "$zip.sha256"

    $want = ((Get-Content -LiteralPath "$zip.sha256" -Raw) -split '\s+' | Where-Object { $_ })[0]
    if (-not $want -or $want -notmatch '^[0-9a-fA-F]{64}$') { Fail "$name.zip.sha256 holds no SHA-256; nothing was installed" }
    $got = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($got -ne $want.ToLowerInvariant()) {
      Fail "$name.zip's SHA-256 is $got, but $name.zip.sha256 says $($want.ToLowerInvariant()): the download is damaged or was altered, so nothing was installed"
    }
    Say "SHA-256 checked: $got"

    $x = Join-Path $tmp 'x'
    Expand-Archive -LiteralPath $zip -DestinationPath $x
    $src = Join-Path $x $name
    if (-not (Test-Path -LiteralPath (Join-Path $src 'simee.exe')) -or -not (Test-Path -LiteralPath (Join-Path $src 'emu.exe'))) {
      Fail "$name.zip has no simee.exe and emu.exe"
    }
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    foreach ($item in Get-ChildItem -LiteralPath $src) {
      if ($item.Name -in 'LICENSE', 'README.md', 'CHANGELOG.md') { continue }
      $dest = Join-Path $dir $item.Name
      if (Test-Path -LiteralPath $dest) {
        try {
          Remove-Item -LiteralPath $dest -Recurse -Force
        } catch {
          Fail "couldn't replace $dest; close simee, emu and the desktop, then run this again"
        }
      }
      Move-Item -LiteralPath $item.FullName -Destination $dest
    }
    # A downloaded file's Mark of the Web makes SmartScreen ask on first run; this copy came
    # through this script, not a browser, so drop any the zip passed on.
    Get-ChildItem -LiteralPath $dir -Recurse -File | Unblock-File
  } finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
  }
  Say "installed simee $v in $dir"

  if (-not $NoModifyPath) {
    if (Add-UserPath $dir) { Say "added $dir to your user PATH; new terminals find simee" }
  }
  if (-not (($env:Path -split ';') -contains $dir)) { $env:Path = "$dir;$env:Path" }

  $simee = Join-Path $dir 'simee.exe'
  & $simee --version
  if ($LASTEXITCODE -ne 0) { Fail 'the installed simee.exe does not run' }
  if ($NoSetup) {
    Say 'next: simee setup (it asks before it downloads anything)'
    return
  }
  & $simee setup --help *> $null
  if ($LASTEXITCODE -ne 0) {
    Say "simee $v has no setup command yet; next: simee doctor, then docs/android.md's quick start"
    return
  }
  & $simee setup
  if ($LASTEXITCODE -ne 0) { Fail "simee setup exited with $LASTEXITCODE; run it again with: simee setup" }
}

Install-Simee -Version $Version -Prefix $Prefix -NoSetup:$NoSetup -NoModifyPath:$NoModifyPath

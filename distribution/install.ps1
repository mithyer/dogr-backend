# Installs dogr-backend (dgrn) on Windows, or updates it:
#
#   .\install.ps1
#
# Into %LOCALAPPDATA%\Programs\dogr-backend (dogr-backend.exe, Microsoft's
# ConPTY beside it), added to your PATH, with dgrn.exe linked to it only if no
# `dgrn` exists. A dgrn that is already there is swapped the planned way (dgrn
# update --from): running terminals keep running. No admin needed.
# DGRN_VERSION=0.2.0 picks a version; DGRN_RELEASES_URL points at another release
# service than this repository's releases page (keep the default in step with DEFAULT_URL in
# crates/dogr-backend/src/releases.rs); DGRN_INSTALL_DIR installs elsewhere.
#
# `-File install.ps1 <release zip> [session]` installs from a zip already
# here, checked by whoever put it here, and removes both files after
# (`dgrn machine add` from another machine does that).

# Its own scope: under `irm | iex` it would otherwise set the caller's variables.
& {
$zip, $session = $args
if ($session) { $env:DGRN_SESSION = $session }
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

# throw, not exit: under `irm | iex`, exit would close the person's window.
function Fail($why) { throw "dgrn: $why" }

$releases = if ($env:DGRN_RELEASES_URL) { $env:DGRN_RELEASES_URL.TrimEnd("/") } else { "https://github.com/mithyer/dogr-backend/releases" }
$dir = if ($env:DGRN_INSTALL_DIR) { $env:DGRN_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\dogr-backend" }
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
if ($arch -ne "AMD64") { Fail "no build for $arch Windows yet (x64 only)" }
$target = "windows-x86_64"
# Windows' own tar opens zips; Git Bash's, often first on PATH, can't.
$tar = Join-Path $env:SystemRoot "System32\tar.exe"
if (-not (Get-Command curl.exe -ErrorAction SilentlyContinue) -or -not (Test-Path $tar)) {
    Fail "needs curl.exe and tar.exe (Windows 10 1803 or newer)"
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) "dgrn-install-$PID"
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
  if ($zip) {
    Copy-Item $zip "$tmp\dgrn.zip"
  } else {
    # Keep this layout in step with crates/dogr-backend/src/releases.rs.
    $manifest = if ($env:DGRN_VERSION) { "$releases/download/v$($env:DGRN_VERSION)/manifest.json" } else { "$releases/latest/download/manifest.json" }
    curl.exe -fsSL $manifest -o "$tmp\manifest.json"
    if ($LASTEXITCODE) { Fail "cannot reach $manifest" }
    $m = Get-Content -Raw "$tmp\manifest.json" | ConvertFrom-Json
    $t = $m.targets.$target
    if (-not $t.url -or -not $t.sha256) { Fail "no build for $target in $manifest" }

    # Tells the release server's download counter a new install from an
    # update; the file is the same either way. Only plain URLs on the release
    # server in use are marked: one with a query or fragment (a mirror's
    # signed URL) is fetched exactly as the manifest gives it.
    $src = if (Test-Path (Join-Path $dir "dogr-backend.exe")) { "update" } else { "install" }
    $plain = $t.url.StartsWith("$releases/", [StringComparison]::Ordinal) -and $t.url.IndexOfAny([char[]]"?#") -lt 0
    $download = if ($plain) { "$($t.url)?src=$src" } else { $t.url }
    curl.exe -fsSL $download -o "$tmp\dgrn.zip"
    if ($LASTEXITCODE) { Fail "download failed: $($t.url)" }
    # .NET, not Get-FileHash: that one fails when PowerShell 7 starts 5.1.
    $stream = [IO.File]::OpenRead("$tmp\dgrn.zip")
    try { $got = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($stream) | ForEach-Object { $_.ToString("x2") }) } finally { $stream.Close() }
    if ($got -ne $t.sha256) { Fail "the download is damaged (checksum mismatch); try again" }
  }
    New-Item -ItemType Directory -Force "$tmp\dgrn" | Out-Null
    & $tar -xf "$tmp\dgrn.zip" -C "$tmp\dgrn"
    $new = "$tmp\dgrn\dogr-backend.exe"
    if ($LASTEXITCODE -or -not (Test-Path "$tmp\dgrn\conpty\conpty.dll")) { Fail "the download holds no complete dgrn" }
    $version = (& $new --version) -replace "^dgrn ", ""
    if ($LASTEXITCODE) { Fail "the downloaded dgrn does not run on this machine" }

    New-Item -ItemType Directory -Force $dir | Out-Null
    $exe = Join-Path $dir "dogr-backend.exe"
    if (Test-Path $exe) {
        # Swapped the planned way, so its terminals keep running.
        & $exe update --from $new | Out-Null
        if ($LASTEXITCODE) { Fail "updating $exe failed (see above)" }
        Write-Host "dgrn updated to $version."
    } else {
        Copy-Item -Recurse -Force "$tmp\dgrn\dogr-backend.exe", "$tmp\dgrn\conpty" $dir
        Write-Host "dgrn $version installed into $dir."
    }
    Copy-Item -Recurse -Force "$tmp\dgrn\THIRD-PARTY-NOTICES" $dir -ErrorAction SilentlyContinue
    if (-not (Get-Command dgrn -ErrorAction SilentlyContinue) -and -not (Test-Path (Join-Path $dir "dgrn.exe"))) {
        New-Item -ItemType HardLink -Path (Join-Path $dir "dgrn.exe") -Target $exe | Out-Null
    }

    # The raw user PATH, so %VARIABLES% in it stay unexpanded and keep their type.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
    $raw = [string]$key.GetValue("Path", "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $listed = $raw -split ";" | Where-Object { $_.Trim().TrimEnd("\") -ieq $dir.TrimEnd("\") }
    if (-not $listed) {
        $kind = if ($key.GetValueNames() -contains "Path") { $key.GetValueKind("Path") } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
        $key.SetValue("Path", $(if ($raw) { "$($raw.TrimEnd(';'));$dir" } else { $dir }), $kind)
        # Setting any user variable tells running programs the environment changed.
        [Environment]::SetEnvironmentVariable("DGRN_INSTALLING", "1", "User")
        [Environment]::SetEnvironmentVariable("DGRN_INSTALLING", $null, "User")
        Write-Host "Added $dir to your PATH: new terminals have dgrn."
    }
    $key.Close()
    if (($env:Path -split ";") -notcontains $dir) { $env:Path += ";$dir" }
    Write-Host "Agents: dgrn --skill. People: dgrn --help."
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    if ($zip) { Remove-Item -Force $zip, $PSCommandPath -ErrorAction SilentlyContinue }
}
} @args

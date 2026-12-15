<#
  Renderer deploy to a self-hosted relay (the relay this PC is set to use).

    npm run deploy:own-relay

  Builds the desktop renderer from this working tree, stages it beside the relay and installs it on
  the relay host with deploy/deploy-release.sh (atomic swap, rollback, verify-release). The upload
  carries no relay binary, so the one installed on the host is kept: a relay source change needs a
  new binary installed by hand.

  Target: the per-user MIXDOG_RELAY_URL (wss://<domain>), reached over ssh as <SshUser>@<domain>.
  The upstream relay is refused; scripts/deploy-remote.ps1 owns its development instance.
#>
[CmdletBinding()]
param(
    [string]$RelayUrl = [Environment]::GetEnvironmentVariable('MIXDOG_RELAY_URL', 'User'),
    [string]$SshUser = 'ubuntu'
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$desktopDir = Join-Path $repo 'apps\desktop'
$relayDir = Join-Path $repo 'apps\relay'
$clock = [Diagnostics.Stopwatch]::StartNew()
function Step([string]$Message) {
    Write-Host ("==> [{0,6:N1}s] {1}" -f $clock.Elapsed.TotalSeconds, $Message) -ForegroundColor Cyan
}

if ([string]::IsNullOrWhiteSpace($RelayUrl)) {
    throw 'MIXDOG_RELAY_URL is not set for this user; pass -RelayUrl wss://<your relay domain>.'
}
$relayUri = [Uri]$RelayUrl.Trim()
# deploy.sh installs the relay on :443 only; another port is a different instance this cannot reach.
if ($relayUri.Scheme -ne 'wss' -or -not $relayUri.IsDefaultPort) {
    throw "The relay URL must be wss://<domain> on the default port; got '$RelayUrl'."
}
# Domain, ssh user and version are spliced into the remote command line below.
# A trailing dot names the same host and would slip past the upstream check.
$domain = $relayUri.Host.ToLowerInvariant().TrimEnd('.')
if ($domain -notmatch '^[a-z0-9.-]+$') { throw "Unexpected relay domain '$domain'." }
if ($domain -eq '192-255-139-161.sslip.io' -or $domain.EndsWith('.192-255-139-161.sslip.io')) {
    throw "Refusing the upstream relay ($domain); this command deploys only to a relay you host."
}
if ($SshUser -notmatch '^[a-z_][a-z0-9_-]*$') { throw "Unexpected ssh user '$SshUser'." }
$version = [string](Get-Content (Join-Path $desktopDir 'package.json') -Raw | ConvertFrom-Json).version
if ($version -notmatch '^(\d+\.\d+\.\d+)(?:[0-9A-Za-z.+_-]*)$') { throw "Unexpected desktop version '$version'." }
$releaseTag = "v$($Matches[1])"
$target = "$SshUser@$domain"

Step 'building the desktop renderer'
$previousTargets = $env:MIXDOG_ELECTRON_BUILD_TARGETS
$previousUnminified = $env:MIXDOG_DEV_UNMINIFIED
Push-Location $desktopDir
try {
    $env:MIXDOG_ELECTRON_BUILD_TARGETS = 'renderer'
    Remove-Item Env:MIXDOG_DEV_UNMINIFIED -ErrorAction SilentlyContinue
    & npx.cmd electron-vite build
    if ($LASTEXITCODE -ne 0) { throw "renderer build exited with $LASTEXITCODE" }
}
finally {
    $env:MIXDOG_ELECTRON_BUILD_TARGETS = $previousTargets
    $env:MIXDOG_DEV_UNMINIFIED = $previousUnminified
    Pop-Location
}

Step 'staging the web renderer beside the relay'
& npm.cmd run stage:web --prefix $relayDir
if ($LASTEXITCODE -ne 0) { throw "stage:web exited with $LASTEXITCODE" }
$indexSha = (Get-FileHash (Join-Path $relayDir 'renderer\index.html') -Algorithm SHA256).Hash.ToLowerInvariant()

$name = 'mixdog-own-relay-' + [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssZ') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
$archive = Join-Path ([IO.Path]::GetTempPath()) "$name.tar"
try {
    Step 'packaging deploy/ and renderer/'
    # System32's bsdtar: a GNU tar earlier on PATH reads the drive colon as a remote host.
    & (Join-Path $env:SystemRoot 'System32\tar.exe') -C $relayDir -cf $archive deploy renderer
    if ($LASTEXITCODE -ne 0) { throw "tar exited with $LASTEXITCODE" }
    $archiveSha = (Get-FileHash $archive -Algorithm SHA256).Hash.ToLowerInvariant()

    Step "uploading to $target"
    # The Windows OpenSSH client can exit non-zero after a completed transfer or command, so neither
    # exit code is trusted: the host checks the archive hash and prints a marker when the release ran.
    $sshOptions = @('-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=accept-new')
    & scp.exe -q @sshOptions $archive "${target}:/tmp/$name.tar"

    Step "installing $releaseTag on $domain"
    $done = 'MIXDOG_OWN_RELAY_RELEASED'
    # No double quotes: Windows PowerShell drops them from a native argument.
    # The checkout writes .service/.conf with CRLF (text=auto); the host needs the committed LF.
    $remote = "s=/tmp/$name; t=/tmp/$name.tar; rm -rf `$s; " +
        "{ mkdir -m 0700 `$s && echo '$archiveSha  /tmp/$name.tar' | sha256sum -c --quiet && " +
        "tar -xf `$t -C `$s && sed -i 's/\r`$//' `$s/deploy/*.service `$s/deploy/*.conf && " +
        "sudo bash `$s/deploy/deploy-release.sh $domain $releaseTag $version && echo $done; } 2>&1; " +
        "rm -rf `$s `$t"
    $output = @(& ssh.exe @sshOptions $target $remote)
    $output | ForEach-Object { Write-Host $_ }
    if ($output -notcontains $done) {
        throw "The relay host did not report a completed release; its output is above."
    }
}
finally {
    Remove-Item -LiteralPath $archive -Force -ErrorAction SilentlyContinue
}

Step 'verifying the public endpoint'
$ready = Invoke-RestMethod -Uri "https://$domain/readyz" -TimeoutSec 30
if ($ready.status -ne 'ready' -or $ready.indexSha256 -ne $indexSha) {
    throw "https://$domain/readyz does not report the uploaded renderer (status=$($ready.status), index=$($ready.indexSha256), expected $indexSha)."
}
Write-Host "deployed $releaseTag to https://$domain (index $indexSha)"

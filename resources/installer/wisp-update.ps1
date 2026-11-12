# Wisp update checker (notify-only).
#
# Checks whether the official GlazeWM project published a newer release and
# notifies the user. It never downloads, installs, or removes anything, so
# the locally built Wisp (with its animations and fixes) stays untouched and
# Zebar can never sneak back in.
#
# Scheduled weekly via the "Wisp Auto-Update" task, and available manually
# through the "Buscar actualizaciones" shortcut.

$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$appDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$logFile = Join-Path $env:TEMP 'wisp-update.log'

function Write-Log([string] $Message) {
  "$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')  $Message" |
    Add-Content -Path $logFile -Encoding UTF8
}

try {
  Write-Log '=== Wisp update check started. ==='

  # Fetch the latest release metadata from GitHub.
  $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/glzr-io/glazewm/releases/latest' `
    -Headers @{ 'User-Agent' = 'Wisp-Updater' } -UseBasicParsing
  $latestVersion = $release.tag_name.TrimStart('v')
  Write-Log "Latest official version: $latestVersion."

  # Read the locally installed version.
  $currentVersion = '3.10.0'
  $versionFile = Join-Path $appDir 'version.txt'
  if (Test-Path $versionFile) {
    $currentVersion = (Get-Content $versionFile -ErrorAction Stop).Trim()
  }
  Write-Log "Installed Wisp version: $currentVersion."

  if ([System.Version]$currentVersion -ge [System.Version]$latestVersion) {
    Write-Log 'Wisp is up to date. Nothing to notify.'
    exit 0
  }

  $message = "Wisp ($currentVersion) is up to date, but the official project " +
    "released a newer version: v$latestVersion`n`n" +
    "This build is not updated automatically so your custom features and " +
    "configuration stay intact.`n`n" +
    "Release notes: https://github.com/glzr-io/glazewm/releases/tag/v$latestVersion"

  Write-Log "Newer version available ($currentVersion -> $latestVersion). Notifying user."
  Add-Type -AssemblyName System.Windows.Forms
  [System.Windows.Forms.MessageBox]::Show(
    $message,
    'Wisp - nueva version disponible',
    'OK',
    'Information',
    'Button1',
    'DefaultDesktopOnly'
  ) | Out-Null

  exit 0
}
catch {
  Write-Log "Update check failed: $($_.Exception.Message)"
  exit 1
}
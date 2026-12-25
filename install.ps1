#Requires -Version 5.1
<#
.SYNOPSIS
    Installs Ferrux, a native Windows terminal/workspace multiplexer.
.DESCRIPTION
    Downloads the latest (or a pinned) Ferrux release from GitHub,
    installs it to Program Files, and adds it to the machine PATH.
    Requires administrator privileges; if not already elevated, this
    script relaunches itself with a UAC prompt.
.EXAMPLE
    irm https://raw.githubusercontent.com/peterkure3/ferrux/main/install.ps1 | iex
#>
[CmdletBinding()]
param(
    # A release tag (e.g. "v0.1.0"), or "latest".
    [string]$Version = "latest"
)

$ErrorActionPreference = "Stop"

$Repo = "peterkure3/ferrux"
$InstallDir = Join-Path $env:ProgramFiles "Ferrux"
$AssetName = "ferrux-windows-x64.zip"
$ScriptUrl = "https://raw.githubusercontent.com/$Repo/main/install.ps1"

function Test-Admin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Invoke-Elevate {
    Write-Host "Ferrux installs to '$InstallDir', which needs administrator privileges."
    Write-Host "Requesting elevation (a UAC prompt will appear)..."

    $quotedVersion = $Version.Replace("'", "''")
    $inner = "try { & ([scriptblock]::Create((Invoke-RestMethod -Uri '$ScriptUrl'))) -Version '$quotedVersion'; exit 0 } catch { [Console]::Error.WriteLine(`$_.Exception.Message); exit 1 }"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))
    $arguments = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-EncodedCommand", $encoded)

    try {
        $installer = Start-Process -FilePath "powershell.exe" -ArgumentList $arguments -Verb RunAs -WindowStyle Hidden -PassThru
        # Wait for the installer itself, rather than any background process
        # descendants. Keep the original shell alive to refresh its PATH.
        $installer.Handle | Out-Null
        $installer.WaitForExit()
        if ($installer.ExitCode -ne 0) {
            throw "The elevated installer exited with code $($installer.ExitCode)."
        }
    } catch {
        throw "Ferrux installation was declined or failed: $($_.Exception.Message)"
    }
}

function Get-ReleaseAsset {
    $uri = if ($Version -eq "latest") {
        "https://api.github.com/repos/$Repo/releases/latest"
    } else {
        "https://api.github.com/repos/$Repo/releases/tags/$Version"
    }

    Write-Host "Looking up release '$Version'..."
    $release = Invoke-RestMethod -Uri $uri -Headers @{ "User-Agent" = "ferrux-installer" }

    $asset = $release.assets | Where-Object { $_.name -eq $AssetName }
    if (-not $asset) {
        throw "Release '$($release.tag_name)' has no '$AssetName' asset."
    }
    return $asset
}

function Invoke-DownloadWithProgress {
    param(
        [string]$Uri,
        [string]$OutFile
    )

    $webClient = New-Object System.Net.WebClient
    $progressEventId = "FerruxDownloadProgress"
    $completedEventId = "FerruxDownloadCompleted"

    Register-ObjectEvent -InputObject $webClient -EventName DownloadProgressChanged -SourceIdentifier $progressEventId -Action {
        Write-Progress -Activity "Downloading Ferrux" `
            -Status "$($EventArgs.ProgressPercentage)% ($([math]::Round($EventArgs.BytesReceived / 1MB, 1))MB / $([math]::Round($EventArgs.TotalBytesToReceive / 1MB, 1))MB)" `
            -PercentComplete $EventArgs.ProgressPercentage
    } | Out-Null

    # Register-ObjectEvent action blocks run in their own scope, not the
    # calling function's — $global: is the only reliable way to get the
    # error back out of the event handler.
    $global:FerruxDownloadError = $null
    Register-ObjectEvent -InputObject $webClient -EventName DownloadFileCompleted -SourceIdentifier $completedEventId -Action {
        if ($EventArgs.Error) {
            $global:FerruxDownloadError = $EventArgs.Error
        }
    } | Out-Null

    try {
        $webClient.DownloadFileAsync([Uri]$Uri, $OutFile)
        while ($webClient.IsBusy) {
            Start-Sleep -Milliseconds 100
        }
    } finally {
        Write-Progress -Activity "Downloading Ferrux" -Completed
        Unregister-Event -SourceIdentifier $progressEventId -ErrorAction SilentlyContinue
        Unregister-Event -SourceIdentifier $completedEventId -ErrorAction SilentlyContinue
        $webClient.Dispose()
    }

    $downloadError = $global:FerruxDownloadError
    Remove-Variable -Name FerruxDownloadError -Scope Global -ErrorAction SilentlyContinue
    if ($downloadError) {
        throw $downloadError
    }
}

function Assert-AssetDigest {
    param($Asset, [string]$Path)
    if ($Asset.digest -notmatch '^sha256:([0-9a-fA-F]{64})$') {
        throw "GitHub did not provide a SHA-256 digest for $AssetName."
    }
    $expected = $Matches[1]
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $expected) {
        throw "The downloaded $AssetName does not match its published SHA-256 digest."
    }
}

function Add-FerruxPath {
    # Edit the stored value directly. Reading it through [Environment] expands
    # entries such as %SystemRoot% and would write them back permanently expanded.
    param([Parameter(Mandatory = $true)][Microsoft.Win32.RegistryKey]$Key)
    $stored = [string]$Key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $present = @($stored -split ';' | Where-Object {
        [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ieq $InstallDir.TrimEnd('\')
    })
    if ($present.Count) { return $false }
    $kind = [Microsoft.Win32.RegistryValueKind]::ExpandString
    if (@($Key.GetValueNames()) -contains 'Path') { $kind = $Key.GetValueKind('Path') }
    $updated = (@($stored.TrimEnd(';'), $InstallDir) | Where-Object { $_ }) -join ';'
    $Key.SetValue('Path', $updated, $kind)
    return $true
}

function Install-Ferrux {
    $asset = Get-ReleaseAsset
    # Administrators-only location: a package in the user's temp folder could be
    # replaced between verification and extraction.
    $download = Join-Path $InstallDir ('.ferrux-download-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $download | Out-Null

    try {
        $zip = Join-Path $download $AssetName
        Invoke-DownloadWithProgress -Uri $asset.browser_download_url -OutFile $zip
        Assert-AssetDigest -Asset $asset -Path $zip

        Write-Host "Installing to $InstallDir..."
        Expand-Archive -LiteralPath $zip -DestinationPath $InstallDir -Force
    } finally {
        Remove-Item -LiteralPath $download -Recurse -Force -ErrorAction SilentlyContinue
    }

    Assert-FerruxBinaries

    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment', $true)
    try {
        if (Add-FerruxPath -Key $key) {
            Write-Host "Added $InstallDir to the system PATH."
            # Removing an unset variable makes Windows announce the change to
            # running programs, which a direct registry edit does not.
            [Environment]::SetEnvironmentVariable('FERRUX_PATH_REFRESH', $null, 'Machine')
        }
    } finally {
        $key.Dispose()
    }
}

function Assert-FerruxBinaries {
    foreach ($name in @('ferrux.exe', 'ferrux-daemon.exe')) {
        if (-not (Test-Path -LiteralPath (Join-Path $InstallDir $name) -PathType Leaf)) {
            throw "Installation is incomplete: $name is missing from $InstallDir."
        }
    }
}

function Enable-FerruxCommand {
    Assert-FerruxBinaries
    $installedCli = Join-Path $InstallDir 'ferrux.exe'
    & $installedCli --help | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'The installed Ferrux executable failed its startup check.' }

    # A child process cannot change its parent's environment. This function
    # also runs in the original shell after the elevated installer finishes.
    # Preserve session-only PATH entries and put this installation first.
    $otherEntries = @($env:Path -split ';' | Where-Object {
        $_ -and $_.Trim().TrimEnd('\') -ine $InstallDir.TrimEnd('\')
    })
    $env:Path = (@($InstallDir) + $otherEntries) -join ';'
    $command = Get-Command ferrux -CommandType Application -ErrorAction Stop | Select-Object -First 1
    if ($command.Source -ine $installedCli) {
        throw "Ferrux resolves to $($command.Source), expected $installedCli."
    }
}

function Invoke-FerruxInstaller {
    if (Test-Admin) {
        Install-Ferrux
    } else {
        Invoke-Elevate
    }
    Enable-FerruxCommand
    Write-Host ''
    Write-Host 'Ferrux installed successfully and is available in this terminal.' -ForegroundColor Green
    Write-Host 'Run: ferrux open'
}

Invoke-FerruxInstaller

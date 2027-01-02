# Installs Agento for your account alone, or updates it. In PowerShell:
#
#   irm https://raw.githubusercontent.com/MD220411/Agento/main/assets/install.ps1 | iex
#
# It downloads the program of the newest release, compares it with the
# checksum of the same release and puts it into
# %LOCALAPPDATA%\Programs\Agento. Before it adds that folder to the PATH of
# your account, and before it starts `agento setup`, it asks.
#
# Everything stands in one block. So a script that broke off on its way does
# nothing, and nothing of it stays in this window.

& {
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell downloads very slowly while it draws its progress.
    $ProgressPreference = 'SilentlyContinue'
    $from = 'https://github.com/MD220411/Agento/releases/latest/download'
    # Only for trying this script: another address, and the PATH stays.
    $trial = $env:AGENTO_INSTALL_TRIAL
    if ($trial) { $from = $trial }
    $file = 'agento-x86_64-pc-windows-msvc.exe'
    $dir = "$env:LOCALAPPDATA\Programs\Agento"
    $exe = "$dir\agento.exe"
    $new = "$dir\agento-$PID.exe"
    $web = @{ UseBasicParsing = $true }
    # PowerShell 7 looks there itself.
    if ($env:HTTPS_PROXY -and $PSVersionTable.PSVersion.Major -lt 6) { $web.Proxy = $env:HTTPS_PROXY }

    function Get-Sum($path) {
        if (-not (Test-Path $path)) { return }
        [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash([IO.File]::ReadAllBytes($path))) -replace '-'
    }
    function Confirm-Step($what) {
        if (-not [Environment]::UserInteractive -or [Console]::IsInputRedirected) { return $false }
        Write-Host $what
        try { (Read-Host 'Press Enter for that, or type n to leave it') -match '^(y.*)?$' } catch { $false }
    }

    try {
        if ($env:OS -ne 'Windows_NT') {
            throw 'This script is for Windows. The line for Linux is at https://github.com/MD220411/Agento#quick-start'
        }
        # So some PCs that others manage are set. Below, most of this script would fail.
        if ($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage') {
            throw 'This PC allows scripts only a part of PowerShell. Nothing was installed. Whoever manages it can install Agento by hand: https://github.com/MD220411/Agento/blob/main/docs/install.md#by-hand'
        }
        $me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
        $admin = $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        $cpu = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
        if ($cpu -ne 'AMD64') { throw "There is no version for this processor ($cpu) yet, only for x86_64." }

        Write-Host "Agento is one program of about 8 MB. It goes to $dir, for your account alone."
        try { $sums = Invoke-RestMethod "$from/SHA256SUMS" @web }
        catch {
            throw "The newest version cannot be had from GitHub. Check the connection and, if your network has a proxy, that HTTPS_PROXY names it. Nothing was installed. ($($_.Exception.Message))"
        }
        if ("$sums" -notmatch "(?m)^([0-9a-f]{64}) [ *]$([regex]::Escape($file))\r?$") {
            throw 'What came is not the list of checksums from GitHub, but perhaps the sign-in page of a network. Nothing was installed.'
        }
        $sum = $Matches[1]

        if ((Get-Sum $exe) -eq $sum) {
            Write-Host "$(& $exe --version) is there already and is the newest version."
        } else {
            # Every program can write there, so with administrator rights nothing runs unchecked.
            $before = if (-not $admin) { try { & $exe --version } catch { } }
            try {
                New-Item $dir -ItemType Directory -Force | Out-Null
                New-Item $new | Out-Null
            } catch { throw "Your account cannot write to $dir. Nothing was installed. ($($_.Exception.Message))" }
            Write-Host 'Downloading the newest version ...'
            try { Invoke-WebRequest "$from/$file" -OutFile $new @web }
            catch { throw "The download broke off. Nothing was installed; run this again. ($($_.Exception.Message))" }
            if ((Get-Sum $new) -ne $sum) {
                throw 'The download arrived damaged: its checksum is wrong. Nothing was installed; run this again.'
            }
            # Windows itself or a virus scanner may stop a program without a signature.
            $why = ''
            $now = try { & $new --version } catch { $why = " ($($_.Exception.Message))" }
            if (-not $now) { throw "Windows does not start the new version. Nothing was installed.$why" }

            # Windows cannot replace a program that runs, but it can rename it.
            $old = "$dir\agento.old-$PID"
            try {
                if (Test-Path $exe) { Move-Item $exe $old }
                Move-Item $new $exe
            } catch {
                if (-not (Test-Path $exe) -and (Test-Path $old)) { Move-Item $old $exe }
                throw "$exe cannot be replaced. Nothing was installed. ($($_.Exception.Message))"
            }
            Write-Host "The checksum is right, and $now is installed$(if ($before) { " in place of $before" })."
            Remove-Item "$dir\agento.old*" -ErrorAction SilentlyContinue
            if (Test-Path $old) { Write-Host 'An Agento is still open: it stays the old version until you close it.' }
        }

        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
        # As it is written there, with names such as %USERPROFILE%.
        $path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $all = "$env:Path;$([Environment]::ExpandEnvironmentVariables($path))" -split ';' -replace '\\$'
        if ($all -notcontains $dir) {
            if (Confirm-Step 'So that every new terminal finds `agento`, its folder goes into the PATH of your account.') {
                if ($trial) { Write-Host "Only a trial: $dir would go into the PATH now." }
                else {
                    $key.SetValue('Path', (@($path.TrimEnd(';'), $dir) -ne '' -join ';'), 'ExpandString')
                    # Deletes what is not there, which tells Windows of the change.
                    [Environment]::SetEnvironmentVariable('AGENTO_INSTALL', [NullString]::Value, 'User')
                }
                $env:Path += ";$dir"
            } else { Write-Host "Its folder is not in your PATH, so start it as $exe" }
        }
        $other = Get-Command agento -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($other -and $other.Source -ne $exe) {
            Write-Host "There is another Agento, $($other.Source). Delete it, so that ``agento`` always means the new one."
        }

        if ($admin) {
            Write-Host 'This window has administrator rights, which Agento does not need. Open an ordinary one and run `agento setup` there: it gets what is still missing, such as Podman and a model.'
        } elseif (Confirm-Step '`agento setup` gets what is still missing, such as Podman and a model. It says what and how much, and asks before each part.') {
            & $exe setup
        } else { Write-Host 'Later, `agento setup` gets what is still missing, such as Podman and a model.' }
        $global:LASTEXITCODE = 0
    } catch {
        Write-Host "Agento: $($_.Exception.Message)" -ForegroundColor Red
        $global:LASTEXITCODE = 1
    } finally {
        Remove-Item $new -ErrorAction SilentlyContinue
    }
}

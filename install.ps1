# Installs simplePicker for this user, without administrator rights:
#   irm https://github.com/epileptickid1/simplePicker/releases/latest/download/install.ps1 | iex
& {
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell downloads many times slower while it shows the progress.
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 'Tls12'
    $from = 'https://github.com/epileptickid1/simplePicker/releases/latest/download'
    if ($env:SPICK_RELEASES) { $from = $env:SPICK_RELEASES }
    $dir = Join-Path $HOME '.local\bin'
    $program = Join-Path $dir 'spick.exe'

    $old = Get-Command spick -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($old) { $there = $old.Source } elseif (Test-Path $program) { $there = $program }
    if ($there) {
        Write-Host "simplePicker is installed already: $there`nIt updates itself. To do it at once: spick update"
        return
    }

    $new = Join-Path $dir ('.spick-' + [guid]::NewGuid().ToString('n'))
    New-Item -ItemType Directory -Force $new | Out-Null
    try {
        foreach ($file in 'SHA256SUMS', 'spick.exe') {
            Invoke-WebRequest "$from/$file" -OutFile (Join-Path $new $file) -UseBasicParsing
        }
        $sum = (Get-FileHash (Join-Path $new 'spick.exe') -Algorithm SHA256).Hash
        if (-not (Select-String -Path (Join-Path $new 'SHA256SUMS') -Pattern "^$sum +\*?spick\.exe$" -Quiet)) {
            throw 'The checksum is wrong, nothing was installed. Please try again.'
        }
        $version = & (Join-Path $new 'spick.exe') --version
        if ($LASTEXITCODE -ne 0) { throw 'simplePicker does not run here, nothing was installed.' }
        Move-Item (Join-Path $new 'spick.exe') $program
    } finally {
        Remove-Item $new -Recurse -Force
    }

    # Other variables in PATH must stay as they are, so it is not read with their values.
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    $path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $dirs = [Environment]::ExpandEnvironmentVariables($path).Split(';') | ForEach-Object { $_.TrimEnd('\') }
    if ($dirs -notcontains $dir) {
        $key.SetValue('Path', (@($path.TrimEnd(';'), $dir) -ne '' -join ';'), 'ExpandString')
        # This tells the other programs that PATH is a new one.
        [Environment]::SetEnvironmentVariable('SPICK_INSTALLED', $null, 'User')
    }
    $key.Close()
    if ($env:Path.Split(';').TrimEnd('\') -notcontains $dir) { $env:Path += ";$dir" }
    Write-Host "$version is installed: $program`nRun it in any folder: spick"
}

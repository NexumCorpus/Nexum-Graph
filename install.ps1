[CmdletBinding()]
param(
    [string]$Version,
    [string]$InstallDir = (Join-Path $HOME ".nex\bin"),
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$DefaultReleaseBaseUrl = "https://github.com/NexumCorpus/Nexum-Graph/releases"
$DefaultApiUrl = "https://api.github.com/repos/NexumCorpus/Nexum-Graph/releases/latest"

function Fail([string]$Message) {
    throw $Message
}

function Normalize-Version([string]$Value) {
    if ($Value -match '^v?(\d+\.\d+\.\d+)$') {
        return $Matches[1]
    }
    Fail "Expected version like 0.1.0 or v0.1.0, got: $Value"
}

function Resolve-Version([string]$Candidate, [string]$ReleaseBaseUrl, [string]$ApiUrl) {
    if ($Candidate) {
        return Normalize-Version $Candidate
    }

    if ($ReleaseBaseUrl -ne $DefaultReleaseBaseUrl -and -not $env:NEXUM_GRAPH_API_URL) {
        Fail "Version is required when NEXUM_GRAPH_RELEASE_BASE_URL is overridden."
    }

    $response = Invoke-RestMethod `
        -UseBasicParsing `
        -Uri $ApiUrl `
        -Headers @{
            "User-Agent" = "nexum-graph-installer"
            "Accept" = "application/vnd.github+json"
        }

    if (-not $response.tag_name) {
        Fail "Could not determine latest release from $ApiUrl"
    }

    return Normalize-Version $response.tag_name
}

function Resolve-Target() {
    $architecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
    switch ($architecture) {
        ([System.Runtime.InteropServices.Architecture]::X64) { return "x86_64-pc-windows-msvc" }
        default { Fail "Unsupported Windows architecture: $architecture" }
    }
}

function Download-File([string]$Url, [string]$Destination) {
    Invoke-WebRequest `
        -UseBasicParsing `
        -Uri $Url `
        -OutFile $Destination `
        -Headers @{
            "User-Agent" = "nexum-graph-installer"
            "Accept" = "application/octet-stream"
        }
}

function Get-ExpectedChecksum([string]$ChecksumFile, [string]$AssetName) {
    foreach ($line in Get-Content -LiteralPath $ChecksumFile) {
        if ($line -match '^(?<hash>[0-9a-f]{64})\s{2}(?<name>.+)$' -and $Matches.name -eq $AssetName) {
            return $Matches.hash.ToLowerInvariant()
        }
    }
    Fail "Missing checksum entry for $AssetName"
}

function Ensure-OverwriteAllowed([string]$Path, [switch]$AllowOverwrite) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    $Item = Get-Item -LiteralPath $Path -Force
    if ($Item.PSIsContainer -or ($Item.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
        Fail "Expected a regular file at $Path"
    }
    if (-not $AllowOverwrite) {
        Fail "Refusing to overwrite $Path without -Force"
    }
    if ($Item.IsReadOnly) { Fail "Cannot replace a read-only file at $Path" }
}

function Install-BinaryPair([string]$Bundle, [string]$Directory, [string]$ExpectedVersion, [switch]$AllowOverwrite) {
    $Names = @("nex.exe", "nex-lsp.exe")
    $Stage = Join-Path $Directory ".nex-install"
    # Do not take over a staging directory from another or interrupted install.
    if (Test-Path -LiteralPath $Stage) {
        Fail "Check for an active or interrupted install in $Stage before retrying."
    }
    New-Item -ItemType Directory -Path $Stage -ErrorAction Stop | Out-Null
    $Replacing = $false
    try {
        foreach ($Name in $Names) {
            $Source = Join-Path $Bundle $Name
            if (-not (Test-Path -LiteralPath $Source -PathType Leaf) -or
                ((Get-Item -LiteralPath $Source -Force).Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
                Fail "Missing or invalid binary in archive: $Name"
            }
            Ensure-OverwriteAllowed -Path (Join-Path $Directory $Name) -AllowOverwrite:$AllowOverwrite
        }

        foreach ($Name in $Names) {
            $Staged = Join-Path $Stage $Name
            [System.IO.File]::Copy((Join-Path $Bundle $Name), $Staged)
            $Expected = "$([System.IO.Path]::GetFileNameWithoutExtension($Name)) $ExpectedVersion"
            $Reported = @(& $Staged --version)
            if ($LASTEXITCODE -ne 0) { Fail "$Name --version failed" }
            if ($Reported.Count -ne 1 -or $Reported[0] -cne $Expected) {
                Fail "Expected '$Expected', got '$Reported'"
            }
        }

        $Replacing = $true
        foreach ($Name in $Names) {
            $Destination = Join-Path $Directory $Name
            $Staged = Join-Path $Stage $Name
            if (Test-Path -LiteralPath $Destination) {
                Ensure-OverwriteAllowed -Path $Destination -AllowOverwrite:$AllowOverwrite
                [System.IO.File]::Replace($Staged, $Destination, (Join-Path $Stage "old-$Name"))
            } else {
                [System.IO.File]::Move($Staged, $Destination)
            }
        }
        $Replacing = $false
    }
    finally {
        $KeepStage = $false
        if ($Replacing) {
            foreach ($Name in $Names) {
                try {
                    $Backup = Join-Path $Stage "old-$Name"
                    $Destination = Join-Path $Directory $Name
                    if ([System.IO.File]::Exists($Backup)) {
                        [System.IO.File]::Copy($Backup, $Destination, $true)
                    } elseif (-not [System.IO.File]::Exists((Join-Path $Stage $Name))) {
                        [System.IO.File]::Delete($Destination)
                    }
                } catch {
                    $KeepStage = $true
                    Write-Warning "Rollback incomplete for $Name. Recovery files remain in $Stage"
                }
            }
        }
        if (-not $KeepStage) { Remove-Item -LiteralPath $Stage -Recurse -Force }
    }
}

$ReleaseBaseUrl = if ($env:NEXUM_GRAPH_RELEASE_BASE_URL) {
    $env:NEXUM_GRAPH_RELEASE_BASE_URL.TrimEnd("/")
} else {
    $DefaultReleaseBaseUrl
}

$ApiUrl = if ($env:NEXUM_GRAPH_API_URL) {
    $env:NEXUM_GRAPH_API_URL
} else {
    $DefaultApiUrl
}

$ResolvedVersion = Resolve-Version -Candidate $Version -ReleaseBaseUrl $ReleaseBaseUrl -ApiUrl $ApiUrl
$Tag = "v$ResolvedVersion"
$Target = Resolve-Target
$ArchiveName = "nexum-graph-v$ResolvedVersion-$Target.zip"
$ArchiveUrl = "$ReleaseBaseUrl/download/$Tag/$ArchiveName"
$ChecksumUrl = "$ReleaseBaseUrl/download/$Tag/SHA256SUMS.txt"

$TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("nexum-graph-install-" + [Guid]::NewGuid().ToString("N"))
$ArchivePath = Join-Path $TempRoot $ArchiveName
$ChecksumPath = Join-Path $TempRoot "SHA256SUMS.txt"
$ExtractRoot = Join-Path $TempRoot "extract"

New-Item -ItemType Directory -Path $TempRoot | Out-Null
New-Item -ItemType Directory -Path $ExtractRoot | Out-Null

try {
    Download-File -Url $ChecksumUrl -Destination $ChecksumPath
    Download-File -Url $ArchiveUrl -Destination $ArchivePath

    $ExpectedChecksum = Get-ExpectedChecksum -ChecksumFile $ChecksumPath -AssetName $ArchiveName
    $ActualChecksum = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ExpectedChecksum -ne $ActualChecksum) {
        Fail "Checksum mismatch for $ArchiveName"
    }

    Expand-Archive -LiteralPath $ArchivePath -DestinationPath $ExtractRoot -Force
    $BundleRoot = Get-ChildItem -LiteralPath $ExtractRoot -Directory | Select-Object -First 1
    if (-not $BundleRoot) {
        Fail "Release archive did not contain a bundle directory."
    }

    if (-not $InstallDir) { Fail "Install directory cannot be empty" }
    $InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
    [System.IO.Directory]::CreateDirectory($InstallDir) | Out-Null
    Install-BinaryPair -Bundle $BundleRoot.FullName -Directory $InstallDir `
        -ExpectedVersion $ResolvedVersion -AllowOverwrite:$Force

    Write-Host "Installed nex.exe and nex-lsp.exe to $InstallDir"

    $PathEntries = @()
    foreach ($Scope in @("Process", "User")) {
        $Value = [Environment]::GetEnvironmentVariable("Path", $Scope)
        if ($Value) {
            $PathEntries += $Value.Split(";", [System.StringSplitOptions]::RemoveEmptyEntries)
        }
    }
    if ($PathEntries -notcontains $InstallDir) {
        Write-Host "Add this directory to PATH:"
        Write-Host "  $InstallDir"
        Write-Host ""
        Write-Host "PowerShell:"
        Write-Host "  [Environment]::SetEnvironmentVariable(""Path"", ""$InstallDir;"" + [Environment]::GetEnvironmentVariable(""Path"", ""User""), ""User"")"
    }
}
finally {
    if (Test-Path -LiteralPath $TempRoot) {
        Remove-Item -LiteralPath $TempRoot -Recurse -Force
    }
}

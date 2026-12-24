#requires -Version 5.1
<#
.SYNOPSIS
Signs existing Windows binaries using DigiCert credentials without a desktop login.
.EXAMPLE
.\scripts\sign-windows.ps1 -CheckOnly
.EXAMPLE
.\scripts\sign-windows.ps1 -Path .\target\release\race-overlay.exe, .\target\release\race-launcher.exe, .\target\release\NPClient64.dll
.EXAMPLE
.\scripts\sign-windows.ps1 -EnvFile C:\private\signing.env -Path .\target\debug\race-overlay.exe
#>
[CmdletBinding(DefaultParameterSetName = 'Sign')]
param(
    [Parameter(Mandatory = $true, ParameterSetName = 'Sign')]
    [ValidateNotNullOrEmpty()]
    [string[]] $Path,

    [Parameter(Mandatory = $true, ParameterSetName = 'Check')]
    [switch] $CheckOnly,

    [string] $EnvFile = (Join-Path (Split-Path $PSScriptRoot -Parent) '.env')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$requiredNames = @(
    'SM_HOST', 'SM_API_KEY', 'SM_CLIENT_CERT_FILE',
    'SM_CLIENT_CERT_PASSWORD', 'WINDOWS_CERTIFICATE_THUMBPRINT'
)

# Read only the signing settings. Values are literal, including $, #, = and
# Windows backslashes; never execute or expand text from a dotenv file.
$settings = @{}
if (Test-Path -LiteralPath $EnvFile -PathType Leaf) {
    $envFilePath = (Resolve-Path -LiteralPath $EnvFile).ProviderPath
    $lineNumber = 0
    foreach ($line in [IO.File]::ReadAllLines($envFilePath)) {
        $lineNumber++
        if ($line -notmatch '^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=(.*)$') {
            continue
        }
        $name = $Matches[1]
        if ($name -notin $requiredNames) { continue }
        if ($settings.ContainsKey($name)) {
            throw "Duplicate signing setting $name at line $lineNumber."
        }
        $value = $Matches[2].Trim()
        if ($value.StartsWith('"') -or $value.StartsWith("'")) {
            $quote = $value.Substring(0, 1)
            $end = $value.IndexOf($quote, 1)
            if ($end -lt 1 -or $value.Substring($end + 1).Trim() -notmatch '^(#.*)?$') {
                throw "Invalid quoted signing setting $name at line $lineNumber."
            }
            $value = $value.Substring(1, $end - 1)
        } else {
            # An inline comment must be preceded by whitespace.
            $value = ($value -replace '\s+#.*$', '').TrimEnd()
        }
        $settings[$name] = $value
    }
} elseif ($PSBoundParameters.ContainsKey('EnvFile')) {
    throw 'The specified -EnvFile does not exist.'
}

foreach ($name in $requiredNames) {
    if (-not $settings.ContainsKey($name)) {
        $settings[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    }
    if ([string]::IsNullOrWhiteSpace($settings[$name])) {
        throw "Missing $name. Set it in .env, use -EnvFile, or set the process environment variable."
    }
}

$hostUri = $null
if (-not [Uri]::TryCreate($settings['SM_HOST'], [UriKind]::Absolute, [ref] $hostUri) -or
    $hostUri.Scheme -ne 'https' -or $hostUri.UserInfo) {
    throw 'SM_HOST must be an HTTPS DigiCert clientauth URL without embedded credentials.'
}

$thumbprint = $settings['WINDOWS_CERTIFICATE_THUMBPRINT'] -replace '[\s:\u200e\u200f]', ''
if ($thumbprint -notmatch '^[0-9a-fA-F]{40}$') {
    throw 'WINDOWS_CERTIFICATE_THUMBPRINT must be the 40-character SHA-1 code-signing certificate thumbprint.'
}

$clientCertPath = $settings['SM_CLIENT_CERT_FILE']
if (-not [IO.Path]::IsPathRooted($clientCertPath) -and (Test-Path variable:envFilePath)) {
    $clientCertPath = Join-Path (Split-Path $envFilePath -Parent) $clientCertPath
}
if (-not (Test-Path -LiteralPath $clientCertPath -PathType Leaf)) {
    throw 'SM_CLIENT_CERT_FILE does not point to an existing client authentication certificate.'
}
$settings['SM_CLIENT_CERT_FILE'] = (Resolve-Path -LiteralPath $clientCertPath).ProviderPath

# Validate every input before contacting DigiCert or changing any signature.
$files = @()
if (-not $CheckOnly) {
    foreach ($inputPath in $Path) {
        if (-not (Test-Path -LiteralPath $inputPath -PathType Leaf)) {
            throw "Signing input is not an existing file: $inputPath"
        }
        $files += (Resolve-Path -LiteralPath $inputPath).ProviderPath
    }
    $files = @($files | Select-Object -Unique)
}

$smctl = Get-Command smctl.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
$signtool = Get-Command signtool.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $smctl -or -not $signtool) {
    throw 'Install DigiCert Signing Manager tools and Windows SDK SignTool, and add them to PATH.'
}

function Invoke-SigningTool {
    param([string] $Executable, [string[]] $ToolArguments)
    # Capture output so credentials cannot leak through a tool diagnostic.
    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    $output = & $Executable @ToolArguments 2>&1 | Out-String
    $toolExitCode = $LASTEXITCODE
    foreach ($secretName in @('SM_API_KEY', 'SM_CLIENT_CERT_PASSWORD')) {
        $output = $output.Replace($settings[$secretName], '[redacted]')
    }
    if ($output.Trim()) { Write-Host $output.TrimEnd() }
    if ($toolExitCode -ne 0) {
        throw "Signing tool $([IO.Path]::GetFileName($Executable)) failed (exit $toolExitCode)."
    }
    return $output
}

# Process scope only, restored even when a command fails. Explicitly turn off
# DigiCert ONE Clients authentication for both SMCTL and the KSP used by SignTool.
$settings['SM_DYNAMIC_AUTH'] = 'false'
$previous = @{}
try {
    foreach ($name in $settings.Keys) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        [Environment]::SetEnvironmentVariable($name, $settings[$name], 'Process')
    }

    $null = Invoke-SigningTool $smctl.Source @('healthcheck', '--user', '--dynamic-auth=false')
    $providers = Invoke-SigningTool $smctl.Source @('windows', 'ksp', 'list')
    if ($providers -notmatch 'DigiCert Signing Manager KSP') {
        throw 'DigiCert Signing Manager KSP is not registered. Install the DigiCert KSP component and run smctl windows ksp register from an elevated terminal.'
    }

    $certificatePath = "Cert:\CurrentUser\My\$thumbprint"
    if ($CheckOnly) {
        if (-not (Test-Path -LiteralPath $certificatePath)) {
            Write-Host 'The signing certificate is not in the current-user store yet; signing will try to sync it.'
        }
        Write-Host 'Check completed. Review the credential status above. No files were signed.'
        return
    }

    if (-not (Test-Path -LiteralPath $certificatePath)) {
        $null = Invoke-SigningTool $smctl.Source @('windows', 'certsync', '--dynamic-auth=false')
    }
    if (-not (Test-Path -LiteralPath $certificatePath)) {
        throw 'The requested signing certificate was not synced. Check its thumbprint and DigiCert signing permissions.'
    }
    $certificate = Get-Item -LiteralPath $certificatePath
    if (-not $certificate.HasPrivateKey -or $certificate.NotAfter -le (Get-Date) -or
        $certificate.NotBefore -gt (Get-Date)) {
        throw 'The selected signing certificate is not currently valid or has no associated private key.'
    }

    foreach ($file in $files) {
        Write-Host "Signing $file"
        $null = Invoke-SigningTool $signtool.Source @(
            'sign', '/sha1', $thumbprint, '/fd', 'SHA256',
            '/tr', 'http://timestamp.digicert.com', '/td', 'SHA256', $file
        )
        $null = Invoke-SigningTool $signtool.Source @('verify', '/pa', '/all', '/tw', $file)
        $signature = Get-AuthenticodeSignature -LiteralPath $file
        if ($signature.Status -ne 'Valid' -or -not $signature.SignerCertificate -or
            $signature.SignerCertificate.Thumbprint -ne $thumbprint -or
            -not $signature.TimeStamperCertificate) {
            throw "Signature verification failed for $file (expected signer and timestamp required)."
        }
        Write-Host "Signed and verified $file"
    }
} finally {
    foreach ($name in $previous.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
    }
}

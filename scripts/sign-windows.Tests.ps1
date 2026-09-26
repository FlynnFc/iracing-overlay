# Compatible with Windows PowerShell's bundled Pester 3.4.
# These tests use fake tools and certificates; no DigiCert service is contacted.
$scriptPath = Join-Path $PSScriptRoot 'sign-windows.ps1'

Describe 'Local DigiCert signing' {
    BeforeEach {
        $global:SigningTest = @{
            Calls = @()
            FailSign = $false
            WrongSigner = $false
            MissingTimestamp = $false
            CertificatePresent = $true
            ProviderPresent = $true
            Thumbprint = '0123456789ABCDEF0123456789ABCDEF01234567'
        }
        $testEnv = Join-Path $TestDrive 'signing.env'
        $testExe = Join-Path $TestDrive 'app with spaces.exe'
        Set-Content -LiteralPath $testExe -Value 'fake binary'
        Set-Content -LiteralPath (Join-Path $TestDrive 'client auth.p12') -Value 'fake client cert'
        @'
SM_HOST=https://clientauth.one.digicert.com
SM_API_KEY='key-$literal=#value'
SM_CLIENT_CERT_FILE="client auth.p12"
SM_CLIENT_CERT_PASSWORD='password $literal # = C:\test' # comment
WINDOWS_CERTIFICATE_THUMBPRINT=0123456789ABCDEF0123456789ABCDEF01234567
UNRELATED_SETTING=never-import-this
SM_DYNAMIC_AUTH=true
'@ | Set-Content -LiteralPath $testEnv

        $savedEnvironment = @{}
        foreach ($name in @('SM_HOST', 'SM_API_KEY', 'SM_CLIENT_CERT_FILE',
                'SM_CLIENT_CERT_PASSWORD', 'WINDOWS_CERTIFICATE_THUMBPRINT',
                'SM_DYNAMIC_AUTH', 'UNRELATED_SETTING')) {
            $savedEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        }
        $env:SM_API_KEY = 'previous-key'
        $env:SM_DYNAMIC_AUTH = 'true'
        $env:UNRELATED_SETTING = 'unchanged'

        function global:Test-SigningSmctl {
            $global:SigningTest.Calls += ,@($args)
            $global:SigningTest.ApiKey = $env:SM_API_KEY
            $global:SigningTest.Password = $env:SM_CLIENT_CERT_PASSWORD
            $global:SigningTest.ClientCert = $env:SM_CLIENT_CERT_FILE
            $global:SigningTest.DynamicAuth = $env:SM_DYNAMIC_AUTH
            $global:LASTEXITCODE = 0
            if ($args[0] -eq 'healthcheck') {
                # Simulate a diagnostic containing secrets, to verify redaction.
                Write-Output "Credential diagnostic: $env:SM_API_KEY / $env:SM_CLIENT_CERT_PASSWORD"
            } elseif ($args[1] -eq 'ksp' -and $global:SigningTest.ProviderPresent) {
                Write-Output 'DigiCert Signing Manager KSP'
            } elseif ($args[1] -eq 'certsync') {
                $global:SigningTest.CertificatePresent = $true
            }
        }
        function global:Test-SigningSigntool {
            $global:SigningTest.Calls += ,@($args)
            $global:LASTEXITCODE = 0
            if ($args[0] -eq 'sign' -and $global:SigningTest.FailSign) {
                $global:LASTEXITCODE = 1
            }
        }
        Mock Get-Command { [PSCustomObject]@{ Source = 'Test-SigningSmctl' } } -ParameterFilter { $Name -eq 'smctl.exe' }
        Mock Get-Command { [PSCustomObject]@{ Source = 'Test-SigningSigntool' } } -ParameterFilter { $Name -eq 'signtool.exe' }
        Mock Test-Path { $global:SigningTest.CertificatePresent } -ParameterFilter { $LiteralPath -like 'Cert:\*' }
        Mock Get-Item {
            [PSCustomObject]@{ HasPrivateKey = $true; NotBefore = (Get-Date).AddDays(-1); NotAfter = (Get-Date).AddDays(30) }
        } -ParameterFilter { $LiteralPath -like 'Cert:\*' }
        Mock Get-AuthenticodeSignature {
            $signer = $global:SigningTest.Thumbprint
            if ($global:SigningTest.WrongSigner) { $signer = 'FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF' }
            $timestamp = [PSCustomObject]@{ Subject = 'Test timestamp' }
            if ($global:SigningTest.MissingTimestamp) { $timestamp = $null }
            [PSCustomObject]@{ Status = 'Valid'; SignerCertificate = [PSCustomObject]@{ Thumbprint = $signer }; TimeStamperCertificate = $timestamp }
        }
        Mock Write-Host {}
    }

    AfterEach {
        foreach ($name in $savedEnvironment.Keys) {
            [Environment]::SetEnvironmentVariable($name, $savedEnvironment[$name], 'Process')
        }
        Remove-Item function:\Test-SigningSmctl, function:\Test-SigningSigntool
        Remove-Variable SigningTest -Scope Global
    }

    It 'loads literal credentials, redacts diagnostics and disables desktop authentication' {
        & $scriptPath -EnvFile $testEnv -CheckOnly
        $global:SigningTest.ApiKey | Should Be 'key-$literal=#value'
        $global:SigningTest.Password | Should Be 'password $literal # = C:\test'
        $global:SigningTest.ClientCert | Should Be (Join-Path $TestDrive 'client auth.p12')
        $global:SigningTest.DynamicAuth | Should Be 'false'
        $env:SM_API_KEY | Should Be 'previous-key'
        $env:SM_DYNAMIC_AUTH | Should Be 'true'
        $env:UNRELATED_SETTING | Should Be 'unchanged'
        $global:SigningTest.Calls.Count | Should Be 2
        Assert-MockCalled Write-Host -Times 1 -Exactly -Scope It -ParameterFilter { $Object -like '*[[]redacted]*' }
        Assert-MockCalled Write-Host -Times 0 -Exactly -Scope It -ParameterFilter { $Object -like '*key-$literal*' -or $Object -like '*password $literal*' }
    }

    It 'syncs a missing certificate and signs with a timestamp before verifying' {
        $global:SigningTest.CertificatePresent = $false
        & $scriptPath -EnvFile $testEnv -Path $testExe
        ($global:SigningTest.Calls | ForEach-Object { $_[0] }) -join ',' | Should Be 'healthcheck,windows,windows,sign,verify'
        $global:SigningTest.Calls[2][1] | Should Be 'certsync'
        $global:SigningTest.Calls[3] -contains '/sha1' | Should Be $true
        $global:SigningTest.Calls[3] -contains '/tr' | Should Be $true
        $global:SigningTest.Calls[3] -contains 'SHA256' | Should Be $true
        $global:SigningTest.Calls[3][-1] | Should Be $testExe
        Assert-MockCalled Get-AuthenticodeSignature -Times 1 -Exactly -Scope It
    }

    It 'stops after a signing error and restores the previous environment' {
        $global:SigningTest.FailSign = $true
        { & $scriptPath -EnvFile $testEnv -Path $testExe } | Should Throw 'failed (exit 1)'
        $global:SigningTest.Calls.Count | Should Be 3
        $env:SM_API_KEY | Should Be 'previous-key'
        $env:SM_DYNAMIC_AUTH | Should Be 'true'
        Assert-MockCalled Get-AuthenticodeSignature -Times 0 -Exactly -Scope It
    }

    It 'rejects a valid signature from the wrong signer' {
        $global:SigningTest.WrongSigner = $true
        { & $scriptPath -EnvFile $testEnv -Path $testExe } | Should Throw 'Signature verification failed'
    }

    It 'rejects a signature without a timestamp' {
        $global:SigningTest.MissingTimestamp = $true
        { & $scriptPath -EnvFile $testEnv -Path $testExe } | Should Throw 'Signature verification failed'
    }

    It 'fails clearly if the KSP component is missing' {
        $global:SigningTest.ProviderPresent = $false
        { & $scriptPath -EnvFile $testEnv -CheckOnly } | Should Throw 'KSP is not registered'
        $env:SM_API_KEY | Should Be 'previous-key'
    }

    It 'validates all inputs before calling a tool' {
        { & $scriptPath -EnvFile $testEnv -Path $testExe, (Join-Path $TestDrive 'missing.exe') } | Should Throw 'not an existing file'
        $global:SigningTest.Calls.Count | Should Be 0
    }

    It 'rejects an explicitly missing dotenv file rather than using stale credentials' {
        { & $scriptPath -EnvFile (Join-Path $TestDrive 'missing.env') -CheckOnly } | Should Throw '-EnvFile does not exist'
        $global:SigningTest.Calls.Count | Should Be 0
    }

    It 'rejects malformed quoted credentials without exposing their value' {
        (Get-Content -LiteralPath $testEnv) -replace '^SM_API_KEY=.*$', 'SM_API_KEY="secret-without-closing-quote' | Set-Content -LiteralPath $testEnv
        { & $scriptPath -EnvFile $testEnv -CheckOnly } | Should Throw 'Invalid quoted signing setting SM_API_KEY'
        $global:SigningTest.Calls.Count | Should Be 0
    }
}

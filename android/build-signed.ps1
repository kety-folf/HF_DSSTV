# Builds a release APK signed with the HF_DSSTV release key, on this PC.
# Asks for the keystore password (it is never stored or shown), then runs assembleRelease.
#   .\build-signed.ps1                      # the key in the default place
#   .\build-signed.ps1 -Keystore D:\key.jks
param(
    [string]$Keystore = "$env:USERPROFILE\hf-dsstv-keys\hfdsstv-release.jks"
)
$ErrorActionPreference = "Stop"
if (-not (Test-Path $Keystore)) { throw "No keystore at $Keystore" }

$secure = Read-Host -AsSecureString "Keystore password"
$bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
try {
    $env:HF_KEYSTORE = $Keystore
    $env:HF_KEYSTORE_PASSWORD = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr)
    if (-not $env:ANDROID_HOME) { $env:ANDROID_HOME = "$env:LOCALAPPDATA\Android\Sdk" }
    # online: the release build's lint check fetches its own lint jar the first time
    & "$PSScriptRoot\gradlew.bat" assembleRelease
    if ($LASTEXITCODE -ne 0) { throw "assembleRelease failed ($LASTEXITCODE)" }
} finally {
    # leave no password behind in this shell
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
    Remove-Item Env:HF_KEYSTORE_PASSWORD, Env:HF_KEYSTORE -ErrorAction SilentlyContinue
}
$apk = "$PSScriptRoot\app\build\outputs\apk\release\app-release.apk"
Write-Host "Signed APK: $apk"

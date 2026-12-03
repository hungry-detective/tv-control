# Builds tv-mirror.apk (the TV side app) without Gradle or Android Studio.
# Needs: JDK 17+ and the Android SDK (build-tools + one platform). Set ANDROID_HOME if the SDK is elsewhere.
# Signs with %USERPROFILE%\.android\debug.keystore (made if missing). Output: ..\tv-mirror.apk
$ErrorActionPreference = 'Stop'
$src = Join-Path $PSScriptRoot 'tv-app'
$out = Join-Path (Split-Path $PSScriptRoot) 'tv-mirror.apk'
$sdk = $env:ANDROID_HOME
if (-not $sdk) { $sdk = Join-Path $env:LOCALAPPDATA 'Android\Sdk' }
if (-not (Test-Path $sdk)) { throw "Android SDK not found. Set ANDROID_HOME." }
$bt  = (Get-ChildItem "$sdk\build-tools" -Directory | Sort-Object { [version]($_.Name -replace '[^0-9.].*$','') } | Select-Object -Last 1).FullName
$jar = (Get-ChildItem "$sdk\platforms\*\android.jar" | Sort-Object { [int]($_.Directory.Name -replace '\D','') } | Select-Object -Last 1).FullName
$ks  = Join-Path $env:USERPROFILE '.android\debug.keystore'
if (-not (Test-Path $ks)) {
    New-Item -ItemType Directory -Force (Split-Path $ks) | Out-Null
    & keytool -genkeypair -keystore $ks -storepass android -keypass android -alias androiddebugkey -keyalg RSA -validity 10000 -dname "CN=Android Debug,O=Android,C=US"
}
$b = Join-Path $env:TEMP 'tv-mirror-build'
Remove-Item -Recurse -Force $b -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force "$b\classes", "$b\dex", "$b\gen" | Out-Null
function Invoke-Step { param($exe) & $exe @args; if ($LASTEXITCODE) { throw "$exe failed" } }
Invoke-Step "$bt\aapt2.exe" link -I $jar --manifest "$src\AndroidManifest.xml" --java "$b\gen" -o "$b\unsigned.apk"
$java = Get-ChildItem "$src\src", "$b\gen" -Recurse -Filter *.java | ForEach-Object FullName
Invoke-Step javac -encoding UTF-8 -source 8 -target 8 -nowarn -bootclasspath $jar -classpath $jar -d "$b\classes" @java
$classes = Get-ChildItem "$b\classes" -Recurse -Filter *.class | ForEach-Object FullName
Invoke-Step "$bt\d8.bat" --min-api 21 --lib $jar --output "$b\dex" @classes
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::Open("$b\unsigned.apk", 'Update')
[System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, "$b\dex\classes.dex", 'classes.dex') | Out-Null
$zip.Dispose()
Invoke-Step "$bt\zipalign.exe" -f 4 "$b\unsigned.apk" "$b\aligned.apk"
Invoke-Step "$bt\apksigner.bat" sign --ks $ks --ks-pass pass:android --key-pass pass:android --out $out "$b\aligned.apk"
Write-Host "Built: $out"

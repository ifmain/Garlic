param(
    [ValidateSet('all','windows','android')][string]$Platform = 'all',
    [string]$CoreSource = (Join-Path $PSScriptRoot '../..'),
    [ValidateSet('universal','x86_64')][string]$AndroidAbi = 'universal',
    [string]$AndroidTargetDir = (Join-Path $PSScriptRoot 'rust/target/android'),
    [string]$WindowsCoreTargetDir = (Join-Path $PSScriptRoot '../../.toolchains/garlic-clean-check/target/win'),
    [string]$WindowsSigningContainer,
    [string]$ZxingJar,
    [switch]$SkipCompile,
    [Alias("Prerelease")][switch]$AndroidPrerelease,
    [switch]$AndroidUpgradeCandidate,
    [switch]$AndroidAssembleOnly
)

$ErrorActionPreference = 'Stop'
if ($AndroidUpgradeCandidate) {
    if ($Platform -ne 'android') { throw 'Upgrade candidate requires -Platform android' }
    $AndroidPrerelease = $true
}
if ($AndroidAssembleOnly -and ($Platform -ne 'android' -or !$AndroidPrerelease)) {
    throw 'Assemble-only mode requires an Android prerelease'
}
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
if (Test-Path (Join-Path $repo '.toolchains/activate.ps1')) { . (Join-Path $repo '.toolchains/activate.ps1') }
Add-Type -AssemblyName System.IO.Compression,System.IO.Compression.FileSystem
$rust = Join-Path $PSScriptRoot 'rust'
$manifest = Join-Path $rust 'Cargo.toml'
$releaseVersion = [regex]::Match((Get-Content -Raw -LiteralPath $manifest), '(?m)^version = "([0-9]+\.[0-9]+\.[0-9]+)"').Groups[1].Value
if (!$releaseVersion) { throw 'Missing client release version' }
$destination = Join-Path $repo 'output/garlic-shell'
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('garlic-shell-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch,$destination -Force | Out-Null

function Run([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Failed to run $Program with exit code $LASTEXITCODE" }
}

$previousReservePublisher = $env:GARLIC_RESERVE_PUBLISHER_KEY_B64
try {
    if ($AndroidPrerelease) {
        if (!$env:GARLIC_RESERVE_PUBLISHER_KEY_B64) {
            $publisherFile = Join-Path $env:LOCALAPPDATA 'Garlic/registry-admin/publisher.pub'
            $publicHex = (Get-Content -Raw -LiteralPath $publisherFile).Trim()
            if ($publicHex -notmatch '^[0-9a-fA-F]{64}$') { throw 'Invalid registry public key' }
            $publicBytes = for ($offset=0; $offset -lt 64; $offset+=2) {
                [Convert]::ToByte($publicHex.Substring($offset,2),16)
            }
            $env:GARLIC_RESERVE_PUBLISHER_KEY_B64 = [Convert]::ToBase64String([byte[]]$publicBytes)
        }
        if ([Convert]::FromBase64String($env:GARLIC_RESERVE_PUBLISHER_KEY_B64).Length -ne 32 -or
            $env:GARLIC_RESERVE_PUBLISHER_KEY_B64 -eq 'SAdaWX5yGhVuLgeZ3lzAxTJNxufq8c3UYlCGjsUyFd0=') {
            throw 'Expected a production Ed25519 public key for reserve profiles'
        }
    }
    if ($Platform -in 'all','windows') {
        if (!$SkipCompile) { Run 'cargo' @('build','--release','--bins','--locked','--manifest-path',$manifest) }
        $directoryName=if($AndroidPrerelease){'Garlic'}else{'GarlicDemo'}
        $package=Join-Path $scratch $directoryName
        New-Item -ItemType Directory -Path $package | Out-Null
        foreach ($binary in 'GarlicDemo.exe','GarlicManager.exe') {
            Copy-Item -LiteralPath (Join-Path $rust "target/release/$binary") -Destination $package
        }
        $coreManifest = Join-Path $CoreSource 'Cargo.toml'
        $coreTarget = $WindowsCoreTargetDir
        # Resolve the feature set even when reusing builds; Cargo checks its cache.
        Run 'cargo' @('build','--release','--locked','--manifest-path',$coreManifest,'--target','x86_64-pc-windows-gnullvm','--target-dir',$coreTarget,'-p','garlic-client','--features','alpha','--bin','garlic-internal-network')
        Copy-Item -LiteralPath (Join-Path $coreTarget 'x86_64-pc-windows-gnullvm/release/garlic-internal-network.exe') -Destination $package
        $registryManifest = Join-Path $rust 'registry/Cargo.toml'
        if (!$SkipCompile) {
            Run 'cargo' @('build','--release','--locked','--manifest-path',$registryManifest,'--bin','garlic-snapshot-reader')
        }
        Copy-Item -LiteralPath (Join-Path $rust 'registry/target/release/garlic-snapshot-reader.exe') -Destination $package
        $runtime = Join-Path $CoreSource 'apps/windows/runtime'
        Copy-Item (Join-Path $runtime 'wintun.dll'),(Join-Path $runtime 'vcruntime140.dll') -Destination $package
        Copy-Item (Join-Path $runtime 'assets/licenses') -Destination (Join-Path $package 'licenses') -Recurse
        $windowsName='Garlic-Demo-Windows-x64.zip'
        if($AndroidPrerelease){
            Rename-Item -LiteralPath (Join-Path $package 'GarlicDemo.exe') -NewName 'Garlic.exe'
            $windowsName="Garlic-$releaseVersion-alpha-Windows-x64.zip"
        }
        $zip=Join-Path $scratch $windowsName
        Compress-Archive -LiteralPath $package -DestinationPath $zip -CompressionLevel Optimal
        Move-Item -LiteralPath $zip -Destination (Join-Path $destination $windowsName) -Force
    }
    if ($WindowsSigningContainer) {
        if (!$AndroidPrerelease -or $Platform -notin 'windows','all') {
            throw 'Windows signing requires a Windows prerelease archive'
        }
        & "$PSScriptRoot/windows-installer/build.ps1" -Archive (Join-Path $destination $windowsName) -Version $releaseVersion -KeyContainer $WindowsSigningContainer
    }
    if ($Platform -in 'all','android') {
        $androidTools = Join-Path $env:ANDROID_HOME 'build-tools/35.0.0'
        $androidPlatform = Join-Path $env:ANDROID_HOME 'platforms/android-35/android.jar'
        $ndk = Join-Path $env:ANDROID_HOME 'ndk/27.3.13750724/toolchains/llvm/prebuilt/windows-x86_64/bin'
        $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = Join-Path $ndk 'aarch64-linux-android26-clang.cmd'
        $env:CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER = Join-Path $ndk 'armv7a-linux-androideabi26-clang.cmd'
        $env:CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER = Join-Path $ndk 'x86_64-linux-android26-clang.cmd'
        $env:CC_aarch64_linux_android = $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER
        $env:CC_armv7_linux_androideabi = $env:CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER
        $env:CC_x86_64_linux_android = $env:CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER
        $env:AR_aarch64_linux_android = Join-Path $ndk 'llvm-ar.exe'
        $env:AR_armv7_linux_androideabi = $env:AR_aarch64_linux_android
        $env:AR_x86_64_linux_android = $env:AR_aarch64_linux_android
        $env:CARGO_TARGET_DIR = $AndroidTargetDir
        $androidTargets = [ordered]@{
            'arm64-v8a' = 'aarch64-linux-android'
            'armeabi-v7a' = 'armv7-linux-androideabi'
            'x86_64' = 'x86_64-linux-android'
        }
        if ($AndroidAbi -eq 'x86_64') {
            if ($AndroidPrerelease) {throw 'Prerelease requires all supported ABIs'}
            $androidTargets = [ordered]@{'x86_64'='x86_64-linux-android'}
        }
        foreach ($target in $androidTargets.Values) {
            if (!$SkipCompile -or $AndroidPrerelease) { Run 'cargo' @('build','--release','--lib','--locked','--target',$target,'--manifest-path',$manifest) }
        }
        $unsigned = Join-Path $scratch 'unsigned.apk'
        $aligned = Join-Path $scratch 'aligned.apk'
        $resources = Join-Path $scratch 'android-res'
        $compiledResources = Join-Path $scratch 'android-res.zip'
        New-Item -ItemType Directory -Path (Join-Path $resources 'drawable') | Out-Null
        $brandResources = Join-Path $repo 'apps/android/app/res'
        foreach ($density in 'mdpi','hdpi','xhdpi','xxhdpi','xxxhdpi') {
            foreach ($asset in "mipmap-$density/ic_launcher.png","drawable-$density/ic_garlic_notification.png") {
                $target = Join-Path $resources $asset
                New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
                Copy-Item -LiteralPath (Join-Path $brandResources $asset) -Destination $target
            }
        }
        Run (Join-Path $androidTools 'aapt2.exe') @('compile','--dir',$resources,'-o',$compiledResources)
        $androidManifest = Join-Path $rust 'AndroidManifest.xml'
        $packageName = 'Garlic-Demo-Android.apk'
        $keystore = Join-Path $env:USERPROFILE '.android/debug.keystore'
        $signing = @('--ks-key-alias','androiddebugkey','--ks-pass','pass:android','--key-pass','pass:android')
        if ($AndroidPrerelease) {
            $keystore = $env:GARLIC_ANDROID_KEYSTORE
            if (!$keystore -and !$AndroidAssembleOnly) { throw 'Set GARLIC_ANDROID_KEYSTORE to the release signing key path' }
            $signing = @('--ks-pass','env:GARLIC_ANDROID_STORE_PASSWORD')
            $packageName = "Garlic-$releaseVersion-alpha-Android.apk"
            [xml]$xml = Get-Content -Raw -LiteralPath $androidManifest
            $androidNs = 'http://schemas.android.com/apk/res/android'
            $applicationId = 'ru.ifmain.garlic.preview'
            $appLabel = 'Garlic Preview'
            if ($AndroidUpgradeCandidate) {
                $applicationId = 'ru.ifmain.garlic'
                $appLabel = 'Garlic Beta'
                $packageName = "Garlic-$releaseVersion-alpha-Android-Upgrade.apk"
            }
            $xml.DocumentElement.SetAttribute('package',$applicationId)
            # Keep the Android numbering used by 0.9.39 (versionCode 61).
            $versionCode = 22 + ([version]$releaseVersion).Build
            $xml.DocumentElement.SetAttribute('versionCode',$androidNs,[string]$versionCode) | Out-Null
            $xml.DocumentElement.SetAttribute('versionName',$androidNs,$(if ($AndroidUpgradeCandidate) { $releaseVersion } else { "$releaseVersion-alpha" })) | Out-Null
            $xml.DocumentElement.application.provider.SetAttribute('authorities',$androidNs,($applicationId + '.updates')) | Out-Null
            $xml.DocumentElement.application.SetAttribute('label',$androidNs,$appLabel) | Out-Null
            $androidManifest = Join-Path $scratch 'AndroidManifest.xml'
            $xml.Save($androidManifest)
        }
        Run (Join-Path $androidTools 'aapt2.exe') @('link','-o',$unsigned,'-I',$androidPlatform,
            '--manifest',$androidManifest,$compiledResources)
        $classes=Join-Path $scratch 'classes'
        $dex=Join-Path $scratch 'dex'
        New-Item -ItemType Directory -Path $classes,$dex |Out-Null
        $zxing = if ($ZxingJar) {
            (Resolve-Path -LiteralPath $ZxingJar).Path
        } else {
            $jar = Join-Path $scratch 'zxing-core-3.5.4.jar'
            Run 'curl.exe' @('--fail','--silent','--show-error','--retry','2','--max-time','35',
                'https://repo.maven.apache.org/maven2/com/google/zxing/core/3.5.4/core-3.5.4.jar','--output',$jar)
            $jar
        }
        if ((Get-FileHash -LiteralPath $zxing -Algorithm SHA256).Hash -ne
            '71DE5D89341B5FCF5DD89DA7F44E84D825D0E084CDF3EC77C9ABE26B0F0CEB13') {
            throw 'ZXing dependency checksum mismatch'
        }
        $sources=@(Get-ChildItem (Join-Path $rust 'java') -Recurse -Filter '*.java' | ForEach-Object FullName)
        Run (Join-Path $env:JAVA_HOME 'bin/javac.exe') (@('-encoding','UTF-8','--release','8','-classpath',("$androidPlatform;$zxing"),'-d',$classes)+$sources)
        $classfiles=@(Get-ChildItem $classes -Recurse -Filter '*.class' | ForEach-Object FullName)
        Run (Join-Path $androidTools 'd8.bat') (@('--release','--min-api','26','--lib',$androidPlatform,'--output',$dex,$zxing)+$classfiles)
        $archive = [IO.Compression.ZipFile]::Open($unsigned, [IO.Compression.ZipArchiveMode]::Update)
        try {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,(Join-Path $dex 'classes.dex'),'classes.dex') | Out-Null
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,
                (Join-Path $rust 'assets/ZXing-LICENSE.txt'),'licenses/ZXing-LICENSE.txt') | Out-Null
        } finally { $archive.Dispose() }
        # Android R+ refuses DEFLATEd native libraries. Windows PowerShell 5.1 / .NET Framework
        # silently deflates entries even with NoCompression, so native libraries are added with
        # 'jar -u0f' (stored), which also preserves the method of every existing entry.
        $staging = Join-Path $scratch 'native-staging'
        foreach ($abi in $androidTargets.Keys) {
            $library = Join-Path $env:CARGO_TARGET_DIR "$($androidTargets[$abi])/release/libgarlic_demo.so"
            $stagedLibrary = Join-Path $staging "lib/$abi"
            New-Item -ItemType Directory -Path $stagedLibrary -Force | Out-Null
            Copy-Item -LiteralPath $library -Destination $stagedLibrary
            Run (Join-Path $env:JAVA_HOME 'bin/jar.exe') @('-u0f',$unsigned,'-C',$staging,"lib/$abi/libgarlic_demo.so")
        }
        Run (Join-Path $androidTools 'zipalign.exe') @('-P','16','-f','4',$unsigned,$aligned)
        # Fail fast when a native library or resources.arsc is compressed or misaligned:
        # Android 11+ rejects such packages with INSTALL_FAILED_INVALID_APK.
        $layout = [IO.File]::ReadAllBytes($aligned)
        $eocd = -1
        for ($i = $layout.Length - 22; $i -ge 0; $i--) {
            if ($layout[$i] -eq 0x50 -and $layout[$i+1] -eq 0x4b -and $layout[$i+2] -eq 0x05 -and $layout[$i+3] -eq 0x06) { $eocd = $i; break }
        }
        if ($eocd -lt 0) { throw 'APK central directory not found' }
        $cdOffset = [BitConverter]::ToUInt32($layout, $eocd + 16)
        $cdCount = [BitConverter]::ToUInt16($layout, $eocd + 10)
        $p = $cdOffset
        for ($n = 0; $n -lt $cdCount; $n++) {
            $nameLen = [BitConverter]::ToUInt16($layout, $p + 28)
            $extraLen = [BitConverter]::ToUInt16($layout, $p + 30)
            $commentLen = [BitConverter]::ToUInt16($layout, $p + 32)
            $localOffset = [BitConverter]::ToUInt32($layout, $p + 42)
            $name = [Text.Encoding]::UTF8.GetString($layout, $p + 46, $nameLen)
            if ($name -like 'lib/*.so' -or $name -eq 'resources.arsc') {
                $localNameLen = [BitConverter]::ToUInt16($layout, $localOffset + 26)
                $localExtraLen = [BitConverter]::ToUInt16($layout, $localOffset + 28)
                $method = [BitConverter]::ToUInt16($layout, $localOffset + 8)
                $dataOffset = $localOffset + 30 + $localNameLen + $localExtraLen
                $required = if ($name -like 'lib/*.so') { 4096 } else { 4 }
                if ($method -ne 0 -or ($dataOffset % $required) -ne 0) {
                    throw "APK entry $name must be stored uncompressed and $required-byte aligned (method=$method, alignment=$($dataOffset % $required))"
                }
            }
            $p += 46 + $nameLen + $extraLen + $commentLen
        }
        if ($AndroidAssembleOnly) {
            $unsignedName = $packageName -replace '\.apk$', '-unsigned.apk'
            Copy-Item -LiteralPath $aligned -Destination (Join-Path $destination $unsignedName) -Force
            return
        }
        $apk = Join-Path $scratch $packageName
        $signer = Join-Path $androidTools 'apksigner.bat'
        Run $signer (@('sign','--ks',$keystore) + $signing + @('--out',$apk,$aligned))
        $certificate = & $signer verify --print-certs $apk
        if ($LASTEXITCODE) { throw 'APK signature verification failed' }
        if ($AndroidPrerelease -and $certificate -notcontains 'Signer #1 certificate SHA-256 digest: 37f5fe0a0e7c75a7ae090fedbdb833fe86e81a16328d3df892176eddf56f6bbe') {
            throw 'APK certificate differs from published 0.9.22'
        }
        $archive = [IO.Compression.ZipFile]::OpenRead($apk)
        try {
            if ($null -eq $archive.GetEntry('classes.dex') -or $archive.Entries.Where({ $_.FullName -match '\.(jar|html|js|css)$' }).Count) {
                throw 'Missing VPN service bytecode or unexpected assets in the APK'
            }
            foreach ($abi in $androidTargets.Keys) {
                if ($null -eq $archive.GetEntry("lib/$abi/libgarlic_demo.so")) { throw "Missing ABI $abi" }
            }
        } finally { $archive.Dispose() }
        Move-Item -LiteralPath $apk -Destination (Join-Path $destination $packageName) -Force
        if ($AndroidPrerelease -and $AndroidUpgradeCandidate) {
            Copy-Item -LiteralPath (Join-Path $destination $packageName) -Destination (Join-Path $destination 'garlic-alpha.apk') -Force
        }
    }
    $built = @(
        if ($Platform -in 'all','windows') { $windowsName }
        if ($Platform -in 'all','android') { $packageName }
    )
    $built | ForEach-Object { Get-Item -LiteralPath (Join-Path $destination $_) } | Select-Object Name,Length
} finally {
    $env:GARLIC_RESERVE_PUBLISHER_KEY_B64 = $previousReservePublisher
    $resolved = (Resolve-Path -LiteralPath $scratch).Path
    $temp = [IO.Path]::GetDirectoryName((Join-Path ([IO.Path]::GetTempPath()) 'unused'))
    if ([IO.Path]::GetDirectoryName($resolved) -eq $temp -and
        [IO.Path]::GetFileName($resolved).StartsWith('garlic-shell-')) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

param(
    [ValidateSet('all','windows','android')][string]$Platform = 'all',
    [string]$CoreSource = (Join-Path $PSScriptRoot '../..'),
    [switch]$SkipCompile,
    [switch]$AndroidPrerelease
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
if (Test-Path (Join-Path $repo '.toolchains/activate.ps1')) { . (Join-Path $repo '.toolchains/activate.ps1') }
Add-Type -AssemblyName System.IO.Compression,System.IO.Compression.FileSystem
$rust = Join-Path $PSScriptRoot 'rust'
$manifest = Join-Path $rust 'Cargo.toml'
$destination = Join-Path $repo 'output/garlic-shell'
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('garlic-shell-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch,$destination -Force | Out-Null

function Run([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Failed to run $Program with exit code $LASTEXITCODE" }
}

try {
    if ($Platform -in 'all','windows') {
        if (!$SkipCompile) { Run 'cargo' @('build','--release','--bins','--locked','--manifest-path',$manifest) }
        $package = Join-Path $scratch 'GarlicDemo'
        New-Item -ItemType Directory -Path $package | Out-Null
        foreach ($binary in 'GarlicDemo.exe','GarlicManager.exe') {
            Copy-Item -LiteralPath (Join-Path $rust "target/release/$binary") -Destination $package
        }
        $coreManifest = Join-Path $CoreSource 'Cargo.toml'
        $coreTarget = Join-Path $repo '.toolchains/garlic-clean-check/target/win'
        if (!$SkipCompile) {
            Run 'cargo' @('build','--release','--locked','--manifest-path',$coreManifest,'--target','x86_64-pc-windows-gnullvm','--target-dir',$coreTarget,'-p','garlic-client','--bin','garlic-internal-network')
        }
        Copy-Item -LiteralPath (Join-Path $coreTarget 'x86_64-pc-windows-gnullvm/release/garlic-internal-network.exe') -Destination $package
        $registryManifest = Join-Path $rust 'registry/Cargo.toml'
        if (!$SkipCompile) {
            Run 'cargo' @('build','--release','--locked','--manifest-path',$registryManifest,'--bin','garlic-snapshot-reader')
        }
        Copy-Item -LiteralPath (Join-Path $rust 'registry/target/release/garlic-snapshot-reader.exe') -Destination $package
        $runtime = Join-Path $CoreSource 'apps/windows/runtime'
        Copy-Item (Join-Path $runtime 'wintun.dll'),(Join-Path $runtime 'vcruntime140.dll') -Destination $package
        Copy-Item (Join-Path $runtime 'assets/licenses') -Destination (Join-Path $package 'licenses') -Recurse
        $zip = Join-Path $scratch 'Garlic-Demo-Windows-x64.zip'
        Compress-Archive -LiteralPath $package -DestinationPath $zip -CompressionLevel Optimal
        Move-Item -LiteralPath $zip -Destination (Join-Path $destination 'Garlic-Demo-Windows-x64.zip') -Force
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
        $env:CARGO_TARGET_DIR = Join-Path $rust 'target/android'
        $androidTargets = [ordered]@{
            'arm64-v8a' = 'aarch64-linux-android'
            'armeabi-v7a' = 'armv7-linux-androideabi'
            'x86_64' = 'x86_64-linux-android'
        }
        foreach ($target in $androidTargets.Values) {
            if (!$SkipCompile) { Run 'cargo' @('build','--release','--lib','--locked','--target',$target,'--manifest-path',$manifest) }
        }
        $unsigned = Join-Path $scratch 'unsigned.apk'
        $aligned = Join-Path $scratch 'aligned.apk'
        $resources = Join-Path $scratch 'android-res'
        $compiledResources = Join-Path $scratch 'android-res.zip'
        New-Item -ItemType Directory -Path (Join-Path $resources 'drawable') | Out-Null
        Copy-Item -LiteralPath (Join-Path $rust 'assets/garlic-mark.png') -Destination (Join-Path $resources 'drawable/garlic_mark.png')
        Copy-Item -LiteralPath (Join-Path $rust 'assets/garlic_icon.xml') -Destination (Join-Path $resources 'drawable')
        Run (Join-Path $androidTools 'aapt2.exe') @('compile','--dir',$resources,'-o',$compiledResources)
        $androidManifest = Join-Path $rust 'AndroidManifest.xml'
        $packageName = 'Garlic-Demo-Android.apk'
        $keystore = Join-Path $env:USERPROFILE '.android/debug.keystore'
        $signing = @('--ks-key-alias','androiddebugkey','--ks-pass','pass:android','--key-pass','pass:android')
        if ($AndroidPrerelease) {
            $keystore = $env:GARLIC_ANDROID_KEYSTORE
            if (!$keystore) { throw 'Set GARLIC_ANDROID_KEYSTORE to the release signing key path' }
            $signing = @('--ks-pass','env:GARLIC_ANDROID_STORE_PASSWORD')
            $packageName = 'Garlic-0.9.23-alpha-Android.apk'
            [xml]$xml = Get-Content -Raw -LiteralPath $androidManifest
            $androidNs = 'http://schemas.android.com/apk/res/android'
            $xml.DocumentElement.SetAttribute('package','ru.ifmain.garlic.preview')
            $xml.DocumentElement.SetAttribute('versionCode',$androidNs,'46') | Out-Null
            $xml.DocumentElement.SetAttribute('versionName',$androidNs,'0.9.23-alpha') | Out-Null
            $xml.DocumentElement.application.SetAttribute('label',$androidNs,'Garlic Preview') | Out-Null
            $androidManifest = Join-Path $scratch 'AndroidManifest.xml'
            $xml.Save($androidManifest)
        }
        Run (Join-Path $androidTools 'aapt2.exe') @('link','-o',$unsigned,'-I',$androidPlatform,
            '--manifest',$androidManifest,$compiledResources)
        $archive = [IO.Compression.ZipFile]::Open($unsigned, [IO.Compression.ZipArchiveMode]::Update)
        try {
            foreach ($abi in $androidTargets.Keys) {
                $library = Join-Path $env:CARGO_TARGET_DIR "$($androidTargets[$abi])/release/libgarlic_demo.so"
                [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $library,
                    "lib/$abi/libgarlic_demo.so", [IO.Compression.CompressionLevel]::NoCompression) | Out-Null
            }
        } finally { $archive.Dispose() }
        Run (Join-Path $androidTools 'zipalign.exe') @('-P','16','-f','4',$unsigned,$aligned)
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
            if ($archive.Entries.Where({ $_.FullName -match '\.(dex|jar|html|js|css)$' }).Count) {
                throw 'Unexpected JVM or browser assets in the APK'
            }
            foreach ($abi in $androidTargets.Keys) {
                if ($null -eq $archive.GetEntry("lib/$abi/libgarlic_demo.so")) { throw "Missing ABI $abi" }
            }
        } finally { $archive.Dispose() }
        Move-Item -LiteralPath $apk -Destination (Join-Path $destination $packageName) -Force
    }
    $built = @(
        if ($Platform -in 'all','windows') { 'Garlic-Demo-Windows-x64.zip' }
        if ($Platform -in 'all','android') { $packageName }
    )
    $built | ForEach-Object { Get-Item -LiteralPath (Join-Path $destination $_) } | Select-Object Name,Length
} finally {
    $resolved = (Resolve-Path -LiteralPath $scratch).Path
    $temp = [IO.Path]::GetDirectoryName((Join-Path ([IO.Path]::GetTempPath()) 'unused'))
    if ([IO.Path]::GetDirectoryName($resolved) -eq $temp -and
        [IO.Path]::GetFileName($resolved).StartsWith('garlic-shell-')) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

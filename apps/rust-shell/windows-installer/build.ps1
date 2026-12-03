param([Parameter(Mandatory)][string]$Archive,[Parameter(Mandatory)][version]$Version,
      [Parameter(Mandatory)][string]$KeyContainer)
$ErrorActionPreference='Stop'
if ($Version.Revision -ge 0 -or $Version.Build -lt 0) {throw 'Expected three-part version'}
$archivePath=(Resolve-Path -LiteralPath $Archive).Path
$out=Split-Path $archivePath
$work=(New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ("garlic-setup-"+[guid]::NewGuid()))).FullName
$previousVersion=$env:GARLIC_INSTALL_VERSION
$previousFiles=$env:GARLIC_INSTALL_FILES
Push-Location $work
try {
    Expand-Archive -LiteralPath $archivePath -DestinationPath $work
    $payload=Join-Path $work 'Garlic'
    if (!(Test-Path -LiteralPath "$payload/Garlic.exe")) {throw 'Missing Rust client'}
    $entries=foreach($file in Get-ChildItem $payload -Recurse -File | Sort-Object FullName) {
        $path=$file.FullName.Substring($payload.Length+1).Replace('\','/')
        if ($path -notmatch '^[A-Za-z0-9._/-]+$') {throw 'Unexpected file name'}
        "    (`"$path`", include_bytes!(r#`"Garlic/$path`"#)),"
    }
    @('&[')+$entries+@(']') | Set-Content files.rs -Encoding utf8
    $v="$($Version.Major),$($Version.Minor),$($Version.Build),0"
    Copy-Item "$PSScriptRoot/../../windows/runtime/assets/branding/garlic.ico" logo.ico
    @"
1 ICON "logo.ico"
1 24 "setup.manifest"
1 VERSIONINFO
FILEVERSION $v
PRODUCTVERSION $v
BEGIN
 BLOCK "StringFileInfo" BEGIN
  BLOCK "040904b0" BEGIN
   VALUE "ProductName", "Garlic Beta"
   VALUE "ProductVersion", "$Version"
   VALUE "FileVersion", "$Version"
  END
 END
 BLOCK "VarFileInfo" BEGIN
  VALUE "Translation", 0x0409, 1200
 END
END
"@ | Set-Content setup.rc -Encoding ascii
    '<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0"><trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="requireAdministrator" uiAccess="false"/></requestedPrivileges></security></trustInfo></assembly>' | Set-Content setup.manifest -Encoding ascii
    & x86_64-w64-mingw32-windres -i setup.rc -o setup.o -O coff
    if($LASTEXITCODE){throw 'Version resource failed'}
    $name='Garlic-Alpha-Windows-x64.exe'
    $env:GARLIC_INSTALL_VERSION=$Version.ToString()
    $env:GARLIC_INSTALL_FILES=Join-Path $work 'files.rs'
    & rustc --edition 2024 --target x86_64-pc-windows-gnullvm -C opt-level=s -C strip=symbols -C link-arg=setup.o "$PSScriptRoot/installer.rs" -o $name
    if($LASTEXITCODE){throw 'Installer compilation failed'}
    $binary=[IO.File]::ReadAllBytes((Join-Path $work $name))
    if($binary.Length -gt 64MB -or [Diagnostics.FileVersionInfo]::GetVersionInfo((Join-Path $work $name)).ProductVersion -cne $Version.ToString()) {throw 'Legacy client would reject this installer'}
    $c=[Security.Cryptography.CspParameters]::new(24)
    $c.KeyContainerName=$KeyContainer
    $c.Flags=[Security.Cryptography.CspProviderFlags]::UseExistingKey
    $signer=[Security.Cryptography.RSACryptoServiceProvider]::new($c)
    $verify=[Security.Cryptography.RSA]::Create()
    try {
        $sig=$signer.SignData($binary,[Security.Cryptography.HashAlgorithmName]::SHA256,[Security.Cryptography.RSASignaturePadding]::Pkcs1)
        $verify.FromXmlString((Get-Content "$PSScriptRoot/../../windows/release-public.xml" -Raw))
        if(!$verify.VerifyData($binary,$sig,[Security.Cryptography.HashAlgorithmName]::SHA256,[Security.Cryptography.RSASignaturePadding]::Pkcs1)){throw 'Key does not match the legacy client'}
    } finally { $verify.Dispose(); $signer.Dispose() }
    [IO.File]::WriteAllBytes((Join-Path $work "$name.sig"),$sig)
    Copy-Item $name,"$name.sig" -Destination $out
} finally {
    $env:GARLIC_INSTALL_VERSION=$previousVersion
    $env:GARLIC_INSTALL_FILES=$previousFiles
    Pop-Location
    if ([IO.Path]::GetDirectoryName($work) -eq [IO.Path]::GetTempPath().TrimEnd('\')) { Remove-Item -LiteralPath $work -Recurse -Force }
}

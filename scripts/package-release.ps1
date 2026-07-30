param(
    [Parameter(Mandatory = $true)]
    [string]$OutputDirectory
)

$ErrorActionPreference = "Stop"
$packageId = & cargo pkgid -p aardvark
if ($LASTEXITCODE -ne 0) {
    throw "could not read the aardvark package ID from Cargo"
}
$packageId = $packageId.Trim()
$Version = ($packageId -split "#")[-1]
$Version = ($Version -split "@")[-1]
if ($Version -notmatch "^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.-]+)?$") {
    throw "could not derive the aardvark package version from Cargo package ID: $packageId"
}

$packageName = "aardvark-$Version-x86_64-pc-windows-msvc"
$packageRoot = Join-Path $OutputDirectory $packageName
$archive = Join-Path $OutputDirectory "$packageName.zip"
$checksum = "$archive.sha256"

New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null
foreach ($output in @($packageRoot, $archive, $checksum)) {
    if (Test-Path -LiteralPath $output) {
        throw "refusing to reuse existing release output: $output"
    }
}

New-Item -ItemType Directory -Path $packageRoot | Out-Null
New-Item -ItemType Directory -Path (Join-Path $packageRoot "plugins") | Out-Null
New-Item -ItemType Directory -Path (Join-Path $packageRoot "docs") | Out-Null
Copy-Item "target/release/aardvark.exe" $packageRoot

foreach ($plugin in @("archive", "ftp", "smb")) {
    $pluginRoot = Join-Path $packageRoot "plugins/org.aardvark.$plugin"
    New-Item -ItemType Directory -Force -Path $pluginRoot | Out-Null
    Copy-Item "plugins/$plugin/plugin.toml" (Join-Path $pluginRoot "plugin.toml")
    Copy-Item "target/release/aardvark_${plugin}_plugin.dll" $pluginRoot
}

Copy-Item "docs/installation.md" (Join-Path $packageRoot "docs/installation.md")
Copy-Item "docs/releasing.md" (Join-Path $packageRoot "docs/releasing.md")
Copy-Item "docs/native-plugins.md" (Join-Path $packageRoot "docs/native-plugins.md")
Copy-Item "docs/ftp-ftps.md" (Join-Path $packageRoot "docs/ftp-ftps.md")
Copy-Item "docs/smb-qualification.md" (Join-Path $packageRoot "docs/smb-qualification.md")
Copy-Item "sdk/include/aardvark_plugin_v0.h" (Join-Path $packageRoot "docs/aardvark_plugin_v0.h")

& (Join-Path $packageRoot "aardvark.exe") --package-smoke-test
if ($LASTEXITCODE -ne 0) {
    throw "packaged executable smoke test failed with exit code $LASTEXITCODE"
}

Compress-Archive -Path $packageRoot -DestinationPath $archive
$digest = (Get-FileHash -Algorithm SHA256 $archive).Hash.ToLowerInvariant()
"$digest  $packageName.zip" | Set-Content -NoNewline $checksum

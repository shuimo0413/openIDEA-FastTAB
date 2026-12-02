# Test, build, and prepare the FastTAB plugin folder; optionally link it.

[CmdletBinding()]

param([switch]$Link)



$ErrorActionPreference = "Stop"

$env:Path = "$env:USERPROFILE/.cargo/bin;" + $env:Path
# Explicit checks below also work in Windows PowerShell 5.1.

$PSNativeCommandUseErrorActionPreference = $false



function Invoke-CheckedNative {

    param([string]$FilePath, [string[]]$ArgumentList)

    & $FilePath @ArgumentList

    $nativeExitCode = $LASTEXITCODE

    if ($nativeExitCode -ne 0) {

        [Console]::Error.WriteLine("$FilePath failed with exit code $nativeExitCode.")

        exit $nativeExitCode

    }

}



Push-Location $PSScriptRoot

try {

    foreach ($tool in @("cargo", "rustup")) {

        if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {

            throw "$tool not found. Install Rust and reopen the terminal."

        }

    }

    $pluginCli = Get-Command openidea-plugin -ErrorAction SilentlyContinue

    if ($Link -and -not $pluginCli) {

        throw "-Link requires the openidea-plugin CLI."

    }



    Write-Host "==> cargo test"

    Invoke-CheckedNative -FilePath cargo -ArgumentList @("test", "--locked")



    Invoke-CheckedNative -FilePath rustup -ArgumentList @("target", "add", "wasm32-wasip2")

    # Cargo metadata honors CARGO_TARGET_DIR and .cargo/config.toml. No wildcards.

    $metadataJson = & cargo metadata --no-deps --format-version 1

    $metadataExitCode = $LASTEXITCODE

    if ($metadataExitCode -ne 0) {

        [Console]::Error.WriteLine("cargo metadata failed with exit code $metadataExitCode.")

        exit $metadataExitCode

    }

    $metadata = ($metadataJson -join [Environment]::NewLine) | ConvertFrom-Json

    if (-not $metadata.target_directory) { throw "Cargo metadata has no target_directory." }



    Write-Host "==> cargo build --release --target wasm32-wasip2 --lib"

    Invoke-CheckedNative -FilePath cargo -ArgumentList @("build", "--locked", "--release", "--target", "wasm32-wasip2", "--lib")

    $wasm = Join-Path $metadata.target_directory "wasm32-wasip2/release/openidea_plugin_fast_tab.wasm"
    if (-not (Test-Path -LiteralPath $wasm -PathType Leaf)) {

        throw "Expected crate artifact was not produced: $wasm"

    }

    $dist = Join-Path $PSScriptRoot "dist"

    New-Item -ItemType Directory -Force -Path $dist | Out-Null

    $destination = Join-Path $dist "plugin.wasm"

    Copy-Item -LiteralPath $wasm -Destination $destination -Force

    Write-Host "Wrote dist/plugin.wasm ($((Get-Item -LiteralPath $destination).Length) bytes)."



    if ($pluginCli) {

        Write-Host "==> openidea-plugin check"

        Invoke-CheckedNative -FilePath $pluginCli.Source -ArgumentList @("check")

        if ($Link) {

            Write-Host "==> openidea-plugin link"

            Invoke-CheckedNative -FilePath $pluginCli.Source -ArgumentList @("link")

            Write-Host "Linked. In OpenIDEA: Settings > Plugins > Reload"

        }

    } else {

        Write-Warning "openidea-plugin CLI not found: host package validation was skipped."

        Write-Host "Install the plugin folder from OpenIDEA Settings > Plugins > Install Plugin from Disk."

    }

} finally {

    Pop-Location

}


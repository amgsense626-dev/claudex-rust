#!/usr/bin/env pwsh
[CmdletBinding()]
param(
    [string]$Cargo = 'cargo'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$groupFile = Join-Path $PSScriptRoot 'serial-groups.txt'

if (-not (Test-Path -LiteralPath $groupFile -PathType Leaf)) {
    Write-Error "Missing serial group file: $groupFile"
    exit 1
}

$groups = @(
    Get-Content -LiteralPath $groupFile |
        ForEach-Object { $_.Trim() } |
        Where-Object { $_ -and -not $_.StartsWith('#') }
)
if ($groups.Count -eq 0) {
    Write-Error "No serial groups found in $groupFile"
    exit 1
}

Push-Location $root
try {
    $listing = @(& $Cargo test --locked --all-features --bin codeness -- --list 2>&1)
    if ($LASTEXITCODE -ne 0) {
        $listing | Write-Host
        Write-Error "cargo test --list failed with exit code $LASTEXITCODE"
        exit 1
    }
    $tests = @(
        $listing |
            ForEach-Object { "$_" } |
            Where-Object { $_ -match ': test$' } |
            ForEach-Object { $_.Trim() }
    )
    if ($tests.Count -eq 0) {
        Write-Error "cargo test --list did not report any unit tests"
        exit 1
    }

    $missing = @()
    foreach ($group in $groups) {
        $count = @($tests | Where-Object { $_.Contains($group) }).Count
        if ($count -eq 0) {
            $missing += $group
        } else {
            Write-Host "serial group '$group': $count test(s)"
        }
    }
    if ($missing.Count -gt 0) {
        Write-Error ("Serial filters matched no tests: " + ($missing -join ', '))
        exit 1
    }
    Write-Host "Verified $($groups.Count) serial group filters against $($tests.Count) unit tests."
} finally {
    Pop-Location
}

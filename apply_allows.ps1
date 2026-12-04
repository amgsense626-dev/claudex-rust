param()
# Annotate dead_code items as PARK; collect wire suspects separately.

$TsvPath  = "C:\Users\Administrator\AppData\Local\Temp\all_items.tsv"
$RustRoot = "E:\claudex\claudex-rust-main\.claude\worktrees\eloquent-borg-1539b3\rust"
$ALLOW    = '#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)'
$WireOut  = "C:\Users\Administrator\AppData\Local\Temp\wire_items.tsv"

$wireKeywords = @('tool','wire','dispatch','render')
$coreFiles    = @('api','session','tools','tty','agents')

$wireItems = [System.Collections.Generic.List[string]]::new()

# Read TSV: file TAB line TAB itemname
$rows = Import-Csv -Path $TsvPath -Delimiter "`t" -Header @('File','Line','Name')

# Group by file so we can process each file once
$byFile = $rows | Group-Object -Property File

$totalAnnotated = 0

foreach ($grp in $byFile) {
    $relFile = $grp.Name
    $absFile = Join-Path $RustRoot $relFile

    if (-not (Test-Path $absFile)) {
        Write-Host "  SKIP (not found): $relFile"
        continue
    }

    # Classify items; collect wire suspects; collect park line numbers
    $parkLines = [System.Collections.Generic.List[int]]::new()

    foreach ($row in $grp.Group) {
        $name     = $row.Name
        $lineNo   = [int]$row.Line

        # Wire suspect check
        $isWire = $false
        foreach ($kw in $wireKeywords) {
            if ($name -imatch $kw) {
                # check if file is in core path
                foreach ($cf in $coreFiles) {
                    if ($relFile -imatch "(^|[/\\])${cf}([/\\.]|$)") {
                        $isWire = $true; break
                    }
                }
                if ($isWire) { break }
            }
        }

        if ($isWire) {
            $wireItems.Add("$relFile`t$lineNo`t$name")
        } else {
            $parkLines.Add($lineNo)
        }
    }

    if ($parkLines.Count -eq 0) { continue }

    # Read file content
    $lines = [System.IO.File]::ReadAllLines($absFile)
    $lineList = [System.Collections.Generic.List[string]]::new($lines)

    # Sort descending so insertions don't shift earlier indices
    $sorted = $parkLines | Sort-Object -Descending

    $added = 0
    foreach ($ln in $sorted) {
        $idx = $ln - 1  # 0-based
        if ($idx -lt 0 -or $idx -ge $lineList.Count) { continue }

        # Skip if previous line already has the allow
        if ($idx -gt 0 -and $lineList[$idx-1] -match '#\[allow\(dead_code\)\]') { continue }

        # Detect indentation
        $indent = ''
        if ($lineList[$idx] -match '^(\s+)') { $indent = $Matches[1] }

        $lineList.Insert($idx, "$indent$ALLOW")
        $added++
    }

    if ($added -gt 0) {
        [System.IO.File]::WriteAllLines($absFile, $lineList, [System.Text.Encoding]::UTF8)
        Write-Host "  +$added  $relFile"
        $totalAnnotated += $added
    }
}

# Write wire items
$wireItems | Set-Content -Path $WireOut -Encoding UTF8
Write-Host ""
Write-Host "Total PARK annotations inserted: $totalAnnotated"
Write-Host "Wire suspects written to: $WireOut  ($($wireItems.Count) items)"

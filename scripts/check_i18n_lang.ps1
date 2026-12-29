# Checks that every locale file has the same key set as en-US.lang and that
# translations keep matching {{placeholder}} names without single-brace typos.
# Usage: pwsh -File scripts/check_i18n_lang.ps1 [-Strict]
param([switch]$Strict)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$localeDir = Join-Path $root "assets/locales"
$baselinePath = Join-Path $localeDir "en-US.lang"
if (-not (Test-Path $baselinePath)) { Write-Error "missing baseline $baselinePath"; exit 2 }

function Read-Entries([string]$path) {
    $entries = [System.Collections.Generic.Dictionary[string,string]]::new()
    foreach ($line in Get-Content -Path $path -Encoding UTF8) {
        $trimmed = $line.Trim()
        if ($trimmed.Length -eq 0 -or $trimmed.StartsWith("#") -or $trimmed.StartsWith("//")) { continue }
        $index = $trimmed.IndexOf("=")
        if ($index -le 0) { continue }
        $key = $trimmed.Substring(0, $index).Trim()
        if ($key.Length -eq 0) { continue }
        $entries[$key] = $trimmed.Substring($index + 1).Trim()
    }
    return $entries
}

function Placeholders([string]$text) {
    $names = [regex]::Matches($text, '\{\{([A-Za-z_][A-Za-z0-9_]*)\}\}') |
        ForEach-Object { $_.Groups[1].Value } |
        Sort-Object -Unique
    return ($names -join ",")
}

$baseline = Read-Entries $baselinePath
$issues = 0
Get-ChildItem $localeDir -Filter *.lang | Where-Object { $_.Name -ne "en-US.lang" } | ForEach-Object {
    $current = Read-Entries $_.FullName
    $missing = @($baseline.Keys | Where-Object { -not $current.ContainsKey($_) } | Sort-Object)
    $extra = @($current.Keys | Where-Object { -not $baseline.ContainsKey($_) } | Sort-Object)
    if ($missing.Count -gt 0 -or $extra.Count -gt 0) {
        $issues++
        Write-Host "$($_.Name): missing=$($missing.Count) extra=$($extra.Count)" -ForegroundColor Yellow
        $missing | Select-Object -First 10 | ForEach-Object { Write-Host "  missing $_" }
        $extra | Select-Object -First 10 | ForEach-Object { Write-Host "  extra   $_" }
    }
    foreach ($key in $current.Keys) {
        $value = $current[$key]
        $malformed = [regex]::Matches($value, '(?<!\{)\{[A-Za-z_][A-Za-z0-9_]*\}(?!\})')
        if ($malformed.Count -gt 0) {
            $issues++
            Write-Host "$($_.Name): $key uses single-brace placeholder; use {{name}}" -ForegroundColor Yellow
        }
        if ($baseline.ContainsKey($key)) {
            $expected = Placeholders $baseline[$key]
            $actual = Placeholders $value
            if ($expected -ne $actual) {
                $issues++
                Write-Host "$($_.Name): $key placeholder mismatch ($expected vs $actual)" -ForegroundColor Yellow
            }
        }
    }
}
if ($issues -gt 0) {
    if ($Strict) { exit 1 }
    Write-Host "i18n check found $issues issue(s) (non-strict)." -ForegroundColor Yellow
} else {
    Write-Host "i18n keys and placeholders are consistent with en-US.lang." -ForegroundColor Green
}

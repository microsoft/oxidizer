# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# ============================================================================
# Output file management.
#
# Derives a unique, filesystem-safe CSV path per run and appends attempt results
# into it. The ScenarioId is embedded in the filename so two runs that resolve to
# the same run name in the same second still get distinct files.
#
# The clients each write their own header line to their per-attempt file. When
# appending to the shared run file we prepend a leading "name" column (the run's
# -Name) so rows stay attributable after CSVs from different experiments are
# merged into one file for analysis. Results are reconciled by column *name*, not
# position: the shared file's schema is the union of every appended result's
# columns, and a row missing a unioned column (for example an older client build
# that predates a column) is padded with "n/a" rather than dropped. This lets an
# old and a new client build coexist in one merged file without misaligning.
# ============================================================================

#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Get-SafeFileLeaf {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Name)

    $invalid = [System.IO.Path]::GetInvalidFileNameChars()
    $chars = $Name.ToCharArray() | ForEach-Object { if ($invalid -contains $_) { '_' } else { $_ } }
    $leaf = -join $chars
    if ([string]::IsNullOrWhiteSpace($leaf)) { 'run' } else { $leaf }
}

# Escapes a value for use as a single CSV field, quoting only when the value
# contains a delimiter, quote or line break (per RFC 4180).
function ConvertTo-CsvField {
    [CmdletBinding()]
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Value)

    if ($Value -match '[",\r\n]') {
        '"' + ($Value -replace '"', '""') + '"'
    }
    else {
        $Value
    }
}

# Parses a single CSV line into its logical field values, honouring RFC 4180
# double-quoting (a doubled "" inside a quoted field is a literal quote). Header
# rows are plain identifiers, but a prepended "name" value may be quoted, so the
# merged file must be read back with a quote-aware parser rather than a naive
# split on commas. Embedded newlines inside quoted fields are not supported
# because the shared file is processed line by line.
function ConvertFrom-CsvLine {
    [CmdletBinding()]
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Line)

    $fields = [System.Collections.Generic.List[string]]::new()
    $sb = [System.Text.StringBuilder]::new()
    $inQuotes = $false
    $i = 0
    while ($i -lt $Line.Length) {
        $ch = $Line[$i]
        if ($inQuotes) {
            if ($ch -eq '"') {
                if ($i + 1 -lt $Line.Length -and $Line[$i + 1] -eq '"') { [void]$sb.Append('"'); $i += 2; continue }
                $inQuotes = $false; $i++; continue
            }
            [void]$sb.Append($ch); $i++; continue
        }
        if ($ch -eq '"') { $inQuotes = $true; $i++; continue }
        if ($ch -eq ',') { $fields.Add($sb.ToString()); [void]$sb.Clear(); $i++; continue }
        [void]$sb.Append($ch); $i++
    }
    $fields.Add($sb.ToString())
    , $fields.ToArray()
}

# Renders one row's values onto a target schema, matching source columns to
# schema columns by name and padding any column the source lacks with "n/a".
function Format-CsvRow {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string[]]$Columns,
        [Parameter(Mandatory)][AllowEmptyString()][string[]]$Values,
        [Parameter(Mandatory)][string[]]$Schema
    )

    $map = @{}
    for ($k = 0; $k -lt $Columns.Count -and $k -lt $Values.Count; $k++) { $map[$Columns[$k]] = $Values[$k] }
    $fields = foreach ($col in $Schema) {
        $v = if ($map.ContainsKey($col)) { $map[$col] } else { 'n/a' }
        ConvertTo-CsvField -Value $v
    }
    $fields -join ','
}

function Get-ResultsRoot {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$BaseDir)
    Join-Path $BaseDir 'results'
}

# Creates (reserves) an empty, uniquely named CSV file for a run and returns its
# path. Reserving the file up front prevents a same-instant collision with a
# concurrently resolved run.
function New-OutputFile {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$ResultsRoot,
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$ScenarioId
    )

    $dir = Join-Path $ResultsRoot (Get-Date -Format 'yyyy-MM-dd')
    New-Item -ItemType Directory -Force -Path $dir | Out-Null

    $leaf = Get-SafeFileLeaf -Name $Name
    $hex = ($ScenarioId -replace '[^0-9A-Fa-f]', '')
    $idShort = if ($hex.Length -ge 8) { $hex.Substring(0, 8) } else { $hex }
    $timestamp = Get-Date -Format 'yyyyMMdd_HHmmss_fff'

    $path = Join-Path $dir "result_${leaf}_${idShort}_${timestamp}.csv"
    $file = New-Item -ItemType File -Path $path -Force
    $file.FullName
}

# Merges the data rows from a successful attempt's CSV into the shared run file,
# prepending a leading "name" column so merged experiment files stay attributable.
# Columns are reconciled by name: the shared file's schema grows to the union of
# every appended result's columns, and any column a given row lacks is filled with
# "n/a". This keeps rows aligned even when clients (or old and new -RustBin/
# -DotnetBin builds) emit different column sets.
function Add-CsvResult {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$SharedPath,
        [Parameter(Mandatory)][string]$TempPath,
        [Parameter(Mandatory)][AllowEmptyString()][string]$Name
    )

    if (-not (Test-Path -LiteralPath $TempPath)) { return $false }

    $incomingLines = [System.IO.File]::ReadAllLines($TempPath)
    if ($incomingLines.Count -lt 2) { return $false }
    $incomingDataLines = @(
        $incomingLines[1..($incomingLines.Count - 1)] |
            Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    )
    if ($incomingDataLines.Count -eq 0) { return $false }

    # Parse the incoming attempt into columns + rows, giving it a leading 'name'
    # column carrying this run's -Name.
    $incomingCols = , 'name' + (ConvertFrom-CsvLine -Line $incomingLines[0])
    $incomingRows = [System.Collections.Generic.List[string[]]]::new()
    foreach ($line in $incomingDataLines) {
        $incomingRows.Add([string[]](, $Name + (ConvertFrom-CsvLine -Line $line)))
    }

    # Load any rows already merged so the schema can be unioned across builds. The
    # reader is fully materialized (ReadAllLines) so the handle is released before
    # the rewrite below.
    $existingCols = @()
    $existingRows = [System.Collections.Generic.List[string[]]]::new()
    if ((Get-Item -LiteralPath $SharedPath).Length -gt 0) {
        $existingLines = [System.IO.File]::ReadAllLines($SharedPath)
        if ($existingLines.Count -ge 1) {
            $existingCols = ConvertFrom-CsvLine -Line $existingLines[0]
            for ($i = 1; $i -lt $existingLines.Count; $i++) {
                $existingRows.Add([string[]](ConvertFrom-CsvLine -Line $existingLines[$i]))
            }
        }
    }

    # Union the schemas: existing columns first (preserving the order rows were
    # already written under), then any new columns the incoming result introduces.
    $schema = [System.Collections.Generic.List[string]]::new()
    foreach ($c in $existingCols) { $schema.Add($c) }
    foreach ($c in $incomingCols) { if (-not $schema.Contains($c)) { $schema.Add($c) } }
    $schemaArray = [string[]]$schema

    $out = [System.Collections.Generic.List[string]]::new()
    $out.Add((($schemaArray | ForEach-Object { ConvertTo-CsvField -Value $_ }) -join ','))
    foreach ($vals in $existingRows) {
        $out.Add((Format-CsvRow -Columns $existingCols -Values $vals -Schema $schemaArray))
    }
    foreach ($vals in $incomingRows) {
        $out.Add((Format-CsvRow -Columns $incomingCols -Values $vals -Schema $schemaArray))
    }

    # Because every column-union append rewrites the whole shared file (rather than
    # appending), write to a sibling temp file first and then replace atomically, so a
    # failure mid-write cannot truncate results already accumulated from earlier runs.
    $tempOut = $SharedPath + '.' + [Guid]::NewGuid().ToString('N') + '.tmp'
    [System.IO.File]::WriteAllLines($tempOut, [string[]]$out)
    [System.IO.File]::Move($tempOut, $SharedPath, $true)
    $true
}

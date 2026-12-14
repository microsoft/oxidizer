# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# ============================================================================
# Run specification resolver.
#
# Turns a preset selection plus operator overrides into a validated list of
# concrete run specifications. Each run specification drives exactly one output
# CSV and one ScenarioId; worker/concurrency/example sweeps happen inside a run.
#
# Precedence (lowest to highest): baseline defaults -> preset Common -> preset
# Vary value -> operator overrides. Overriding a preset's Vary dimension
# collapses the sweep to the single supplied value.
# ============================================================================

#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Get-BaselineRunSpec {
    [CmdletBinding()]
    param()

    @{
        Example         = @('request-response')
        WorkersMin      = 1;  WorkersMax = 1;  WorkersStep = 1
        ConcurrencyMin  = 10; ConcurrencyMax = 10; ConcurrencyStep = 1
        Duration        = 30
        Rate            = $null
        Warmup          = 5
        ClientSharing   = 'per-worker'
        Pipeline        = 'minimal'
        Compression     = 'none'
        Protocol        = 'http2'
        Repeat          = 1
        MeasureServer   = $false
        Clients         = @('fetch-with-tokio')
    }
}

function Copy-SpecValue {
    param($Value)
    if ($Value -is [array]) { , @($Value) }
    elseif ($Value -is [hashtable]) {
        $clone = @{}
        foreach ($k in $Value.Keys) { $clone[$k] = $Value[$k] }
        $clone
    }
    else { $Value }
}

function Copy-Spec {
    param([hashtable]$Spec)
    $clone = @{}
    foreach ($k in $Spec.Keys) { $clone[$k] = Copy-SpecValue $Spec[$k] }
    $clone
}

function Merge-Layer {
    param([hashtable]$Target, [hashtable]$Source)
    foreach ($k in $Source.Keys) { $Target[$k] = Copy-SpecValue $Source[$k] }
}

function ConvertTo-CanonicalSharing {
    param([string]$Value)
    switch ($Value.ToLowerInvariant()) {
        'shared'      { 'shared' }
        'perworker'   { 'per-worker' }
        'per-worker'  { 'per-worker' }
        'pertask'     { 'per-task' }
        'per-task'    { 'per-task' }
        default       { $Value.ToLowerInvariant() }
    }
}

function ConvertTo-CanonicalExample {
    param([string]$Value)
    switch ($Value.ToLowerInvariant()) {
        'helloworld'       { 'hello-world' }
        'hello-world'      { 'hello-world' }
        'requestresponse'  { 'request-response' }
        'request-response' { 'request-response' }
        'requestresponsestreaming'   { 'request-response-streaming' }
        'request-response-streaming' { 'request-response-streaming' }
        'techempowerjson'  { 'techempower-json' }
        'techempower-json' { 'techempower-json' }
        'jsontransform'    { 'json-transform' }
        'json-transform'   { 'json-transform' }
        default            { $Value.ToLowerInvariant() }
    }
}

# Collapses the scalar/range inputs for one sweep dimension into a canonical
# @{ Min; Max; Step } triple, or $null when the operator supplied none. Rejects
# mixing the scalar form (-Workers) with the range form (-WorkersMin/Max/Step),
# and fills a partially supplied range so it never inherits an unrelated default.
function ConvertTo-CanonicalDimension {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][hashtable]$Overrides
    )

    $scalarKey = $Name
    $minKey = "${Name}Min"; $maxKey = "${Name}Max"; $stepKey = "${Name}Step"

    $hasScalar = $Overrides.ContainsKey($scalarKey)
    $hasRange = $Overrides.ContainsKey($minKey) -or $Overrides.ContainsKey($maxKey) -or $Overrides.ContainsKey($stepKey)

    if ($hasScalar -and $hasRange) {
        throw "Specify either -$scalarKey or the -${minKey}/-${maxKey}/-${stepKey} range for $Name, not both."
    }

    if ($hasScalar) {
        $v = [int]$Overrides[$scalarKey]
        return @{ Min = $v; Max = $v; Step = 1 }
    }

    if (-not $hasRange) { return $null }

    $min = if ($Overrides.ContainsKey($minKey)) { [int]$Overrides[$minKey] } else { [int]$Overrides[$maxKey] }
    $max = if ($Overrides.ContainsKey($maxKey)) { [int]$Overrides[$maxKey] } else { [int]$Overrides[$minKey] }
    $step = if ($Overrides.ContainsKey($stepKey)) { [int]$Overrides[$stepKey] } else { 1 }

    @{ Min = $min; Max = $max; Step = $step }
}

# True when the operator supplied any override for the named sweep dimension, in
# either the scalar (-Name) or range (-NameMin/-NameMax/-NameStep) spelling. A
# preset's vary dimension must collapse to a single run whenever it is overridden,
# and for the numeric sweep dimensions a range override counts just as much as the
# scalar one; checking only the scalar key would leave the sweep expanded and emit
# one run per preset value carrying an identical overridden range.
function Test-DimensionOverridden {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][hashtable]$Overrides
    )

    $Overrides.ContainsKey($Name) -or
    $Overrides.ContainsKey("${Name}Min") -or
    $Overrides.ContainsKey("${Name}Max") -or
    $Overrides.ContainsKey("${Name}Step")
}

function Assert-NoEngineOwnedExtraArgs {
    param([string[]]$ExtraArgs)

    # Flags the engine always emits itself. Passing any through -ExtraArgs would
    # duplicate an option (which the clients reject) or fight the wrapper.
    $engineOwnedFlags = @(
        '--workers', '--concurrency', '--duration', '--requests-per-task', '--rate', '--warmup',
        '--example', '--client', '--client-sharing', '--pipeline', '--compression',
        '--scenario-id', '--csv-output', '--protocol', '--output', '--measure-server'
    )

    foreach ($token in $ExtraArgs) {
        if ($token -like '--*') {
            $flag = ($token -split '=', 2)[0]
            if ($engineOwnedFlags -contains $flag) {
                throw "-ExtraArgs may not include the engine-owned flag '$flag'; it is set from preset/override parameters."
            }
        }
    }
}

# Rejects extra-args tokens that look like a script parameter (a single leading
# dash followed by a letter, e.g. -ScenarioName). Every real client flag is
# double-dash (--task-spawn), so a single-dash token is always a mistyped or
# renamed client.ps1 parameter that PowerShell silently swept into the remaining
# arguments instead of a client flag. Failing here turns that silent passthrough
# (which the client rejects downstream) into a clear, early error. Negative
# numbers (-5) and lone dashes are left alone.
function Assert-ExtraArgsAreClientFlags {
    param([string[]]$ExtraArgs)

    foreach ($token in $ExtraArgs) {
        if ($token -match '^-[A-Za-z]') {
            throw "Unrecognized parameter '$token'. If it is a client.ps1 parameter, check the spelling; if it is a flag for the load client, pass it double-dashed after a '--' separator (for example: -- --task-spawn frequent)."
        }
    }
}

function Test-RunSpec {
    [CmdletBinding()]
    param([Parameter(Mandatory)][pscustomobject]$Spec)

    if ([string]::IsNullOrWhiteSpace($Spec.Server)) { throw 'Server must be a non-empty URL.' }
    # Validate canonical selectors against the same roster used to build launch commands.
    $null = Select-Clients -RequestedNames $Spec.Clients
    if (-not $Spec.Example -or $Spec.Example.Count -eq 0) { throw 'At least one example is required.' }

    if ($Spec.WorkersMin -lt 1) { throw "WorkersMin must be >= 1 (got $($Spec.WorkersMin))." }
    if ($Spec.WorkersMax -lt $Spec.WorkersMin) { throw "WorkersMax ($($Spec.WorkersMax)) must be >= WorkersMin ($($Spec.WorkersMin))." }
    if ($Spec.WorkersStep -lt 1) { throw "WorkersStep must be >= 1 (got $($Spec.WorkersStep))." }

    if ($Spec.ConcurrencyMin -lt 1) { throw "ConcurrencyMin must be >= 1 (got $($Spec.ConcurrencyMin))." }
    if ($Spec.ConcurrencyMax -lt $Spec.ConcurrencyMin) { throw "ConcurrencyMax ($($Spec.ConcurrencyMax)) must be >= ConcurrencyMin ($($Spec.ConcurrencyMin))." }
    if ($Spec.ConcurrencyStep -lt 1) { throw "ConcurrencyStep must be >= 1 (got $($Spec.ConcurrencyStep))." }

    if ($null -ne $Spec.Rate -and ($Spec.Rate -le 0 -or [double]::IsNaN($Spec.Rate) -or [double]::IsInfinity($Spec.Rate))) {
        throw "Rate must be a finite number greater than zero (got $($Spec.Rate))."
    }

    if ($Spec.Warmup -lt 0) { throw "Warmup must be >= 0 (got $($Spec.Warmup))." }
    if ($Spec.Repeat -lt 1) { throw "Repeat must be >= 1 (got $($Spec.Repeat))." }
    if ($Spec.TimeoutSeconds -lt 1) { throw "TimeoutSeconds must be >= 1 (got $($Spec.TimeoutSeconds))." }

    if ($Spec.ExecutionMode -eq 'duration') {
        if ($Spec.Duration -lt 1) { throw "Duration must be >= 1 second (got $($Spec.Duration))." }
    }
    else {
        if ($Spec.RequestsPerTask -lt 1) { throw "RequestsPerTask must be >= 1 (got $($Spec.RequestsPerTask))." }
    }

    if ($Spec.Pipeline -notin @('minimal', 'standard')) { throw "Unknown pipeline '$($Spec.Pipeline)'." }
    if ($Spec.Compression -notin @('none', 'gzip', 'deflate', 'brotli')) { throw "Unknown compression '$($Spec.Compression)'." }
    if ($Spec.ClientSharing -notin @('shared', 'per-worker', 'per-task')) { throw "Unknown client sharing '$($Spec.ClientSharing)'." }
    if ($Spec.Protocol -notin @('http1', 'http2', 'http3')) { throw "Unknown protocol '$($Spec.Protocol)'." }
    if ($Spec.Protocol -eq 'http3' -and ([uri]$Spec.Server).Scheme -ne 'https') {
        throw 'HTTP/3 requires an HTTPS server.'
    }

    $knownExamples = @('hello-world', 'request-response', 'request-response-streaming', 'json', 'json-transform', 'alloc', 'fanout', 'dependency', 'techempower-json')
    foreach ($ex in $Spec.Example) {
        if ($ex -notin $knownExamples) { throw "Unknown example '$ex'." }
    }
}

# Applies operator overrides (excluding dimensions and execution mode, handled
# separately) onto a merged spec hashtable, normalizing enum-like values.
function Set-SimpleOverrides {
    param([hashtable]$Spec, [hashtable]$Overrides)

    foreach ($key in @('ClientSharing', 'Pipeline', 'Compression', 'Protocol', 'Warmup', 'Repeat', 'Example', 'MeasureServer')) {
        if ($Overrides.ContainsKey($key)) { $Spec[$key] = Copy-SpecValue $Overrides[$key] }
    }
}

function Resolve-RunPlan {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Server,
        [string]$PresetName,
        [hashtable]$Overrides = @{},
        [hashtable]$Catalog = (Get-PresetCatalog)
    )

    $preset = $null
    if ($PresetName) {
        if (-not $Catalog.ContainsKey($PresetName)) {
            throw "Unknown preset '$PresetName'. Known presets: $(( $Catalog.Keys | Sort-Object ) -join ', ')."
        }
        $preset = $Catalog[$PresetName]
    }

    if ($Overrides.ContainsKey('ExtraArgs')) {
        Assert-ExtraArgsAreClientFlags -ExtraArgs $Overrides['ExtraArgs']
        Assert-NoEngineOwnedExtraArgs -ExtraArgs $Overrides['ExtraArgs']
    }

    $merged = Get-BaselineRunSpec
    if ($preset -and $preset.ContainsKey('Common')) { Merge-Layer -Target $merged -Source $preset.Common }

    $vary = if ($preset) { $preset['Vary'] } else { $null }
    if ($vary -and -not (Test-DimensionOverridden -Name $vary.Key -Overrides $Overrides)) {
        $varyValues = $vary.Values
        $expanded = $true
    }
    else {
        $varyValues = @($null)
        $expanded = $false
    }

    $workersDim = ConvertTo-CanonicalDimension -Name 'Workers' -Overrides $Overrides
    $concurrencyDim = ConvertTo-CanonicalDimension -Name 'Concurrency' -Overrides $Overrides
    $rateGiven = $Overrides.ContainsKey('Rate')

    if ($rateGiven -and (Test-DimensionOverridden -Name 'Concurrency' -Overrides $Overrides)) {
        throw '-Rate and -Concurrency are mutually exclusive.'
    }
    $presetConfiguresConcurrency = $preset -and $preset.ContainsKey('Common') -and @(
        'ConcurrencyMin', 'ConcurrencyMax', 'ConcurrencyStep' |
            Where-Object { $preset.Common.ContainsKey($_) }
    ).Count -gt 0
    if ($rateGiven -and ($presetConfiguresConcurrency -or ($vary -and $vary.Key -eq 'Concurrency'))) {
        throw "Preset '$PresetName' configures Concurrency and cannot be combined with -Rate."
    }

    # Validate the processor set once, up front, so a malformed or out-of-range
    # -Processors fails before any run starts. The set is global to the invocation.
    $processorsSpec = if ($Overrides.ContainsKey('Processors')) { [string]$Overrides['Processors'] } else { $null }
    $processorList = $null
    if (-not [string]::IsNullOrWhiteSpace($processorsSpec)) {
        $processorList = ConvertTo-ProcessorList -Spec $processorsSpec
        if ($IsWindows) { Assert-ProcessorsWithinHost -Processors $processorList }
    }

    $rptGiven = $Overrides.ContainsKey('RequestsPerTask')
    $durGiven = $Overrides.ContainsKey('Duration')
    if ($rptGiven -and $durGiven) {
        throw '-Duration and -RequestsPerTask are mutually exclusive.'
    }

    $userName = if ($Overrides.ContainsKey('Name')) { [string]$Overrides['Name'] } else { $null }
    $baseName =
        if (-not [string]::IsNullOrWhiteSpace($userName)) { $userName }
        elseif (-not [string]::IsNullOrWhiteSpace($PresetName)) { $PresetName }
        else { 'custom' }
    if ($baseName -match "[\r\n]") {
        throw 'Run names must be single-line and cannot contain carriage returns or line feeds.'
    }

    $plan = @()
    foreach ($varyValue in $varyValues) {
        $spec = Copy-Spec $merged
        if ($null -ne $varyValue) { $spec[$vary.Key] = $varyValue }

        Set-SimpleOverrides -Spec $spec -Overrides $Overrides

        if ($workersDim) { $spec.WorkersMin = $workersDim.Min; $spec.WorkersMax = $workersDim.Max; $spec.WorkersStep = $workersDim.Step }
        if ($concurrencyDim) { $spec.ConcurrencyMin = $concurrencyDim.Min; $spec.ConcurrencyMax = $concurrencyDim.Max; $spec.ConcurrencyStep = $concurrencyDim.Step }
        if ($rateGiven) {
            $spec.Rate = [double]$Overrides['Rate']
            $spec.ConcurrencyMin = 1
            $spec.ConcurrencyMax = 1
            $spec.ConcurrencyStep = 1
        }

        if ($rptGiven) {
            $executionMode = 'requests-per-task'
            $requestsPerTask = [int]$Overrides['RequestsPerTask']
            $duration = $null
        }
        else {
            $executionMode = 'duration'
            $requestsPerTask = $null
            $duration = if ($durGiven) { [int]$Overrides['Duration'] } else { [int]$spec.Duration }
        }

        $warmup = [int]$spec.Warmup
        if ($Overrides.ContainsKey('TimeoutSeconds')) {
            $timeout = [int]$Overrides['TimeoutSeconds']
        }
        elseif ($executionMode -eq 'duration') {
            $timeout = ($warmup + $duration) * 5
        }
        else {
            $timeout = 600
        }

        $scenarioName = if ($expanded) { "${baseName}_$varyValue" } else { $baseName }

        if (($null -ne $processorList) -and [int]$spec.WorkersMax -gt $processorList.Count) {
            Write-Warning ("Run '{0}' sweeps up to {1} workers but pins to {2} processor(s); workers will oversubscribe the pinned set." -f $scenarioName, [int]$spec.WorkersMax, $processorList.Count)
        }

        $examples = @($spec.Example | ForEach-Object { ConvertTo-CanonicalExample ([string]$_) })
        $requestedClients = if ($Overrides.ContainsKey('Clients')) {
            @($Overrides['Clients'])
        }
        else {
            @($spec.Clients)
        }
        $clients = @(
            $requestedClients |
                ForEach-Object { ([string]$_) -split ',' } |
                ForEach-Object { $_.Trim() } |
                Where-Object { -not [string]::IsNullOrWhiteSpace($_) } |
                ForEach-Object { $_.ToLowerInvariant() } |
                Select-Object -Unique
        )

        $resolved = [pscustomobject]@{
            Name            = $scenarioName
            Server          = $Server
            Example         = $examples
            WorkersMin      = [int]$spec.WorkersMin
            WorkersMax      = [int]$spec.WorkersMax
            WorkersStep     = [int]$spec.WorkersStep
            ConcurrencyMin  = [int]$spec.ConcurrencyMin
            ConcurrencyMax  = [int]$spec.ConcurrencyMax
            ConcurrencyStep = [int]$spec.ConcurrencyStep
            ExecutionMode   = $executionMode
            Duration        = $duration
            RequestsPerTask = $requestsPerTask
            Rate            = if ($null -eq $spec.Rate) { $null } else { [double]$spec.Rate }
            Warmup          = $warmup
            TimeoutSeconds  = $timeout
            ClientSharing   = ConvertTo-CanonicalSharing ([string]$spec.ClientSharing)
            Pipeline        = ([string]$spec.Pipeline).ToLowerInvariant()
            Compression     = ([string]$spec.Compression).ToLowerInvariant()
            Protocol        = ([string]$spec.Protocol).ToLowerInvariant()
            Repeat          = [int]$spec.Repeat
            MeasureServer   = [bool]$spec.MeasureServer
            Processors      = $processorsSpec
            Clients         = $clients
            ExtraArgs       = if ($Overrides.ContainsKey('ExtraArgs')) { @($Overrides['ExtraArgs']) } else { @() }
        }

        Test-RunSpec -Spec $resolved
        $plan += $resolved
    }

    , $plan
}

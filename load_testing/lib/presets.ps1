# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# ============================================================================
# Preset catalog.
#
# A preset is a named, data-only description of a load-test scenario. It never
# invokes the engine directly; the entrypoint (client.ps1) resolves a preset
# plus any operator overrides into concrete run specifications.
#
# Shape:
#   <name> = @{
#       Description = 'human-readable summary'
#       Common      = @{ <RunSpec field> = <value>; ... }   # applied to every run
#       Vary        = @{ Key = '<RunSpec field>'; Values = @(...) }  # optional sweep
#   }
#
# When Vary is present the preset expands into one run per value, and each run's
# name is derived as "<preset>_<value>". When Vary is absent the preset
# is a single run. Worker/concurrency sweeps happen *inside* a run and are not
# expressed via Vary.
# ============================================================================

#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Get-PresetCatalog {
    [CmdletBinding()]
    param()

    @{
        workers = @{
            Description = 'Throughput vs worker count (2..64 step 2) at fixed concurrency 100.'
            Common      = @{
                WorkersMin = 2; WorkersMax = 64; WorkersStep = 2
                ConcurrencyMin = 100; ConcurrencyMax = 100
            }
        }

        concurrency = @{
            Description = 'Throughput vs concurrency (50..3000 step 50) at fixed 16 workers.'
            Common      = @{
                WorkersMin = 16; WorkersMax = 16
                ConcurrencyMin = 50; ConcurrencyMax = 3000; ConcurrencyStep = 50
            }
        }

        low_concurrency = @{
            Description = 'Single connection (concurrency 1) across worker counts 2..64 step 2.'
            Common      = @{
                WorkersMin = 2; WorkersMax = 64; WorkersStep = 2
                ConcurrencyMin = 1; ConcurrencyMax = 1
            }
        }

        examples = @{
            Description = 'Compare fixed-length, streaming, and hello-world endpoints at 40 workers / 100 concurrency.'
            Common      = @{
                WorkersMin = 40; WorkersMax = 40
                ConcurrencyMin = 100; ConcurrencyMax = 100
                Example = @('request-response', 'request-response-streaming', 'hello-world')
            }
        }

        compression = @{
            Description = 'Compression algorithms on the JSON endpoint at 8 workers / 100 concurrency.'
            Common      = @{
                WorkersMin = 8; WorkersMax = 8
                ConcurrencyMin = 100; ConcurrencyMax = 100
                Duration = 30
                Example = @('json')
                Pipeline = 'minimal'
            }
            Vary        = @{ Key = 'Compression'; Values = @('none', 'gzip', 'deflate', 'brotli') }
        }

        client_sharing = @{
            Description = 'Client sharing strategies (shared vs per-worker) at 40 workers / 100 concurrency.'
            Common      = @{
                WorkersMin = 40; WorkersMax = 40
                ConcurrencyMin = 100; ConcurrencyMax = 100
            }
            Vary        = @{ Key = 'ClientSharing'; Values = @('shared', 'per-worker') }
        }

        realistic = @{
            Description = 'Standard pipeline + gzip on the JSON endpoint, workers 2..64 step 2 at concurrency 100.'
            Common      = @{
                WorkersMin = 2; WorkersMax = 64; WorkersStep = 2
                ConcurrencyMin = 100; ConcurrencyMax = 100
                Example = @('json')
                Pipeline = 'standard'
                Compression = 'gzip'
            }
        }

        validation = @{
            Description = 'Quick smoke test of core endpoints, 5s duration, shared clients.'
            Common      = @{
                Example = @('request-response', 'request-response-streaming', 'hello-world')
                Duration = 5
                ClientSharing = 'shared'
            }
        }
    }
}

// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Collections.Concurrent;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json.Serialization;

namespace HttpLoadServer;

/// <summary>
/// Coordinates the server half of a client-controlled measurement window.
/// </summary>
/// <remarks>
/// The load client calls <c>/control/start</c> after warmup and <c>/control/end</c> after the
/// measured requests complete. Request counts are split by processor to avoid one contended
/// counter and to expose how broadly the serving work was distributed.
/// </remarks>
public sealed class MeasurementControl
{
    private readonly int _processorCount;
    private readonly string _serverConfiguration;
    private readonly Lock _gate = new();
    private readonly ConcurrentDictionary<int, ProcessorCounter> _requestsByProcessor = new();
    private Window? _window;

    public MeasurementControl(int processorCount, ServingLayer servingLayer)
    {
        _processorCount = processorCount;
        _serverConfiguration = servingLayer.ConfigurationName();
    }

    /// <summary>Records one served workload request against its current processor.</summary>
    public void CountRequest()
    {
        var processor = Thread.GetCurrentProcessorId();
        var counter = _requestsByProcessor.GetOrAdd(processor, static _ => new ProcessorCounter());
        Interlocked.Increment(ref counter.Value);
    }

    /// <summary>Arms a new window from the current request and process counters.</summary>
    /// <remarks>Starting again replaces an abandoned window left by a terminated client.</remarks>
    public StartAck Start()
    {
        lock (_gate)
        {
            var requests = SnapshotRequests();
            _window = new Window(Stopwatch.GetTimestamp(), requests, ProcessSnapshot.Capture());
            return new StartAck(requests.Values.Sum());
        }
    }

    /// <summary>Closes the armed window and reports the resources consumed within it.</summary>
    /// <returns>The report, or <see langword="null"/> when no window is armed.</returns>
    public ServerReport? End()
    {
        Window? start;
        lock (_gate)
        {
            start = _window;
            _window = null;
        }

        if (start is null)
        {
            return null;
        }

        var end = ProcessSnapshot.Capture();
        var requests = SnapshotRequests()
            .ToDictionary(
                pair => pair.Key,
                pair => pair.Value - start.Requests.GetValueOrDefault(pair.Key));
        var requestCount = requests.Values.Sum();
        var completionProcessorsUsed = requests.Values.Count(count => count > 0);
        var busiest = requests.Values.DefaultIfEmpty().Max();
        var duration = Stopwatch.GetElapsedTime(start.Timestamp);
        var processorTime = end.ProcessorTime - start.Process.ProcessorTime;
        var cycles = end.Cycles.HasValue && start.Process.Cycles.HasValue
            ? end.Cycles.Value >= start.Process.Cycles.Value
                ? end.Cycles.Value - start.Process.Cycles.Value
                : 0
            : (ulong?)null;
        var availableSeconds = duration.TotalSeconds * _processorCount;
        var perRequest = requestCount == 0 ? 0 : processorTime.TotalMicroseconds / requestCount;

        return new ServerReport(
            _serverConfiguration,
            requestCount,
            duration.TotalSeconds,
            _processorCount,
            completionProcessorsUsed,
            requestCount == 0 ? 0 : busiest * 100.0 / requestCount,
            processorTime.TotalSeconds,
            availableSeconds == 0 ? 0 : processorTime.TotalSeconds * 100.0 / availableSeconds,
            perRequest,
            cycles,
            cycles.HasValue && requestCount > 0 ? cycles.Value / (ulong)requestCount : null,
            null,
            null,
            null,
            null,
            end.WorkingSetBytes,
            end.PeakWorkingSetBytes,
            end.PrivateBytes);
    }

    private Dictionary<int, long> SnapshotRequests() =>
        _requestsByProcessor.ToDictionary(pair => pair.Key, pair => Volatile.Read(ref pair.Value.Value));

    private sealed record Window(
        long Timestamp,
        Dictionary<int, long> Requests,
        ProcessSnapshot Process);

    private sealed class ProcessorCounter
    {
        public long Value;
    }
}

/// <summary>Acknowledges a newly armed window with its starting request count.</summary>
public sealed record StartAck(
    [property: JsonPropertyName("requests_at_start")] long RequestsAtStart);

/// <summary>Server resource usage and request distribution for one measurement window.</summary>
/// <remarks>
/// End working set and end private bytes are point-in-time readings captured when the window
/// closes. Peak working set is the process-lifetime high-water mark because it cannot be reset.
/// </remarks>
public sealed record ServerReport(
    [property: JsonPropertyName("server_configuration")] string ServerConfiguration,
    [property: JsonPropertyName("requests")] long Requests,
    [property: JsonPropertyName("duration_secs")] double DurationSeconds,
    [property: JsonPropertyName("processors")] int Processors,
    [property: JsonPropertyName("completion_processors_used")] int CompletionProcessorsUsed,
    [property: JsonPropertyName("busiest_completion_processor_pct")] double BusiestCompletionProcessorPercentage,
    [property: JsonPropertyName("processor_time_secs")] double ProcessorTimeSeconds,
    [property: JsonPropertyName("processor_usage_pct")] double ProcessorUsagePercentage,
    [property: JsonPropertyName("us_per_req")] double MicrosecondsPerRequest,
    [property: JsonPropertyName("cycles")] ulong? Cycles,
    [property: JsonPropertyName("cycles_per_req")] ulong? CyclesPerRequest,
    [property: JsonPropertyName("reads_per_req")] double? ReadsPerRequest,
    [property: JsonPropertyName("bytes_per_read")] double? BytesPerRead,
    [property: JsonPropertyName("writes_per_req")] double? WritesPerRequest,
    [property: JsonPropertyName("bytes_per_write")] double? BytesPerWrite,
    [property: JsonPropertyName("end_working_set_bytes")] long EndWorkingSetBytes,
    [property: JsonPropertyName("peak_working_set_bytes")] long PeakWorkingSetBytes,
    [property: JsonPropertyName("end_private_bytes")] long EndPrivateBytes);

/// <summary>A point-in-time reading of cumulative process counters and memory levels.</summary>
/// <remarks>
/// Processor time and cycles are differenced across a window. Memory values are levels: working
/// set and private bytes describe the end snapshot, while peak working set spans process lifetime.
/// </remarks>
internal sealed record ProcessSnapshot(
    TimeSpan ProcessorTime,
    ulong? Cycles,
    long WorkingSetBytes,
    long PeakWorkingSetBytes,
    long PrivateBytes)
{
    public static ProcessSnapshot Capture()
    {
        using var process = Process.GetCurrentProcess();
        process.Refresh();
        return new ProcessSnapshot(
            process.TotalProcessorTime,
            ProcessCycles.Query(process),
            process.WorkingSet64,
            process.PeakWorkingSet64,
            process.PrivateMemorySize64);
    }
}

/// <summary>Reads the platform's cumulative process cycle counter.</summary>
internal static class ProcessCycles
{
    /// <summary>
    /// Reads cumulative process cycles when available on Windows; returns <see langword="null"/>
    /// on other platforms or when the Windows counter cannot be read.
    /// </summary>
    public static ulong? Query(Process process)
    {
        if (!OperatingSystem.IsWindows())
        {
            return null;
        }

        return QueryProcessCycleTime(process.Handle, out var cycles) ? cycles : null;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool QueryProcessCycleTime(IntPtr processHandle, out ulong cycleTime);
}

// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Diagnostics;
using System.Net;
using System.Runtime.ExceptionServices;

namespace HttpLoad;

/// <summary>
/// Immutable execution settings for one validated load-test scenario.
/// </summary>
internal sealed class ScenarioOptions
{
    public TimeSpan Duration { get; init; }

    public int? RequestsPerTask { get; init; }

    public required Uri Server { get; init; }

    public TimeSpan Warmup { get; init; }

    public int Workers { get; init; }

    public int ConcurrencyPerWorker { get; init; }

    public ClientSharing ClientSharing { get; init; } = ClientSharing.Shared;

    public Version Protocol { get; init; } = HttpVersion.Version20;

    public ResponseCompression Compression { get; init; } = ResponseCompression.None;
}

/// <summary>
/// Executes load-test scenarios and coordinates their process-wide measurements.
/// </summary>
internal static class LoadTester
{
    public static async Task<Statistics> RunScenario(
        IExample example,
        ScenarioOptions options)
    {
        var totalTasks = options.Workers * options.ConcurrencyPerWorker;
        if (totalTasks <= 0)
        {
            throw new InvalidOperationException("At least one worker task is required to run the scenario.");
        }

        var measurement = new MeasurementCoordinator(totalTasks, options.Workers);
        var sharedClient = options.ClientSharing == ClientSharing.Shared
            ? CreateClient(options.Protocol, options.Compression)
            : null;

        var workerTasks = Enumerable.Range(0, options.Workers).Select(_ =>
        {
            return Task.Run(async () =>
            {
                HttpClient workerClient = sharedClient ?? CreateClient(options.Protocol, options.Compression);

                var requestLoopTasks = Enumerable.Range(0, options.ConcurrencyPerWorker).Select(_ =>
                {
                    return RunRequestLoopTask(
                        workerClient,
                        example,
                        options.Server,
                        options.Warmup,
                        options.Duration,
                        options.RequestsPerTask,
                        measurement);
                }).ToArray();

                try
                {
                    return (await Task.WhenAll(requestLoopTasks)).Aggregate(new Statistics(), (acc, result) => acc + result);
                }
                finally
                {
                    if (sharedClient == null)
                    {
                        workerClient.Dispose();
                    }
                }
            });
        }).ToArray();

        var result = (await Task.WhenAll(workerTasks)).Aggregate(new Statistics(), (acc, result) => acc + result);

        sharedClient?.Dispose();

        result.TotalProcessorTime = measurement.TotalProcessorTime;
        result.TotalBytesAllocated = measurement.TotalAllocatedBytes;
        result.TotalProcessorCycles = measurement.TotalProcessorCycles;
        result.LatencyP50Microseconds = measurement.LatencyP50Microseconds;
        result.LatencyP90Microseconds = measurement.LatencyP90Microseconds;
        result.LatencyP95Microseconds = measurement.LatencyP95Microseconds;
        result.LatencyP99Microseconds = measurement.LatencyP99Microseconds;
        result.LatencyP999Microseconds = measurement.LatencyP999Microseconds;
        result.LatencyMaxMicroseconds = measurement.LatencyMaxMicroseconds;
        result.LatencySamples = measurement.LatencySamples;
        if (measurement.TotalDuration != TimeSpan.Zero)
        {
            result.ActualDuration = measurement.TotalDuration;
        }

        return result;
    }

    private static HttpClient CreateClient(Version protocol, ResponseCompression compression)
    {
        var decompressionMethod = compression switch
        {
            ResponseCompression.Gzip => DecompressionMethods.GZip,
            ResponseCompression.Deflate => DecompressionMethods.Deflate,
            _ => DecompressionMethods.None
        };

        var handler = new HttpClientHandler
        {
            ServerCertificateCustomValidationCallback = (message, cert, chain, errors) => true,
            AutomaticDecompression = decompressionMethod
        };

        return new HttpClient(handler)
        {
            Timeout = Timeout.InfiniteTimeSpan,
            DefaultRequestVersion = protocol,
            DefaultVersionPolicy = HttpVersionPolicy.RequestVersionExact,
        };
    }

    private static async Task<Statistics> RunRequestLoopTask(
        HttpClient client,
        IExample behavior,
        Uri server,
        TimeSpan warmup,
        TimeSpan duration,
        int? requestsPerTask,
        MeasurementCoordinator measurement)
    {
        UriBuilder builder = new UriBuilder(server)
        {
            Path = behavior.Path
        };
        var url = builder.Uri;

        var stopwatch = Stopwatch.StartNew();

        // Send warmup requests
        while (stopwatch.Elapsed < warmup)
        {
            try
            {
                await behavior.RunAsync(client, url);
            }
            catch (Exception)
            {
                // for warmup, ignore exceptions
            }
        }

        // Capture resource usage before measured phase once all workers are ready
        await measurement.WaitForMeasurementStartAsync().ConfigureAwait(false);

        stopwatch.Restart();
        var result = new Statistics();
        ExceptionDispatchInfo? capturedException = null;
        ValueTask completionWaiter = default;

        try
        {
            if (requestsPerTask is int requestCount)
            {
                for (var requestIndex = 0; requestIndex < requestCount; requestIndex++)
                {
                    await ExecuteMeasuredRequestAsync(client, behavior, url, measurement, result);
                }
            }
            else
            {
                while (stopwatch.Elapsed < duration)
                {
                    await ExecuteMeasuredRequestAsync(client, behavior, url, measurement, result);
                }
            }
        }
        catch (Exception ex)
        {
            capturedException = ExceptionDispatchInfo.Capture(ex);
        }
        finally
        {
            stopwatch.Stop();
            result.ActualDuration = stopwatch.Elapsed;
            completionWaiter = measurement.WaitForMeasurementCompletionAsync();
        }

        await completionWaiter.ConfigureAwait(false);
        capturedException?.Throw();
        return result;
    }

    private static async Task ExecuteMeasuredRequestAsync(
        HttpClient client,
        IExample behavior,
        Uri url,
        MeasurementCoordinator measurement,
        Statistics result)
    {
        var requestStartedAt = Stopwatch.GetTimestamp();
        long requestCompletedAt;
        try
        {
            await behavior.RunAsync(client, url);
            requestCompletedAt = Stopwatch.GetTimestamp();
        }
        catch (Exception)
        {
            result.Failure++;
            result.Total++;
            return;
        }

        measurement.RecordSuccessfulRequestLatency(requestStartedAt, requestCompletedAt);
        result.Success++;
        result.Total++;
    }

    internal sealed class MeasurementCoordinator
    {
        private readonly int _expectedWorkers;
        private readonly LatencyHistogram _requestLatencies;
        private readonly Func<MeasurementSnapshot> _captureSnapshot;
        private readonly Func<TimeSpan>? _durationProvider;
        private int _startedCount;
        private int _completedCount;
        private MeasurementSnapshot _startSnapshot;
        private long _totalProcessorTicks;
        private long _totalAllocatedBytes;
        private ulong _totalProcessorCycles;
        private TimeSpan _totalDuration;
        private Stopwatch? _stopwatch;
        private readonly TaskCompletionSource<bool> _startGate = new(TaskCreationOptions.RunContinuationsAsynchronously);
        private readonly TaskCompletionSource<bool> _completionGate = new(TaskCreationOptions.RunContinuationsAsynchronously);

        public MeasurementCoordinator(
            int expectedWorkers,
            int workerCount,
            Func<MeasurementSnapshot>? captureSnapshot = null,
            Func<TimeSpan>? durationProvider = null)
        {
            if (expectedWorkers <= 0)
            {
                throw new ArgumentOutOfRangeException(nameof(expectedWorkers), "expectedWorkers must be greater than zero.");
            }

            _expectedWorkers = expectedWorkers;
            _requestLatencies = new LatencyHistogram(workerCount);
            _captureSnapshot = captureSnapshot ?? CaptureCurrentProcessSnapshot;
            _durationProvider = durationProvider;
        }

        public void RecordSuccessfulRequestLatency(long startTimestamp, long endTimestamp)
        {
            _requestLatencies.RecordElapsed(startTimestamp, endTimestamp);
        }

        public ValueTask WaitForMeasurementStartAsync()
        {
            var count = Interlocked.Increment(ref _startedCount);
            if (count == _expectedWorkers)
            {
                try
                {
                    _startSnapshot = _captureSnapshot();
                    _stopwatch = Stopwatch.StartNew();
                    _startGate.TrySetResult(true);
                }
                catch (Exception ex)
                {
                    _startGate.TrySetException(ex);
                }
            }
            else if (count > _expectedWorkers)
            {
                throw new InvalidOperationException("Measurement start barrier exceeded expected worker count.");
            }

            return new ValueTask(_startGate.Task);
        }

        public ValueTask WaitForMeasurementCompletionAsync()
        {
            var count = Interlocked.Increment(ref _completedCount);
            if (count == _expectedWorkers)
            {
                try
                {
                    var endSnapshot = _captureSnapshot();
                    var stopwatch = _stopwatch ?? throw new InvalidOperationException("Measurement has not been started.");
                    stopwatch.Stop();
                    _totalDuration = _durationProvider?.Invoke() ?? stopwatch.Elapsed;

                    _totalProcessorTicks = endSnapshot.ProcessorTicks - _startSnapshot.ProcessorTicks;
                    _totalAllocatedBytes = endSnapshot.AllocatedBytes - _startSnapshot.AllocatedBytes;
                    _totalProcessorCycles = endSnapshot.ProcessorCycles - _startSnapshot.ProcessorCycles;

                    _completionGate.TrySetResult(true);
                }
                catch (Exception ex)
                {
                    _completionGate.TrySetException(ex);
                }
            }
            else if (count > _expectedWorkers)
            {
                throw new InvalidOperationException("Measurement completion barrier exceeded expected worker count.");
            }

            return new ValueTask(_completionGate.Task);
        }

        public TimeSpan TotalProcessorTime => new TimeSpan(_totalProcessorTicks);

        public long TotalAllocatedBytes => _totalAllocatedBytes;

        public ulong TotalProcessorCycles => _totalProcessorCycles;

        public ulong? LatencyP50Microseconds => _requestLatencies.Percentile(50);

        public ulong? LatencyP90Microseconds => _requestLatencies.Percentile(90);

        public ulong? LatencyP95Microseconds => _requestLatencies.Percentile(95);

        public ulong? LatencyP99Microseconds => _requestLatencies.Percentile(99);

        public ulong? LatencyP999Microseconds => _requestLatencies.Permille(999);

        public ulong? LatencyMaxMicroseconds => _requestLatencies.Maximum;

        public ulong LatencySamples => _requestLatencies.Count;

        public TimeSpan TotalDuration => _totalDuration;

        internal readonly record struct MeasurementSnapshot(
            long ProcessorTicks,
            long AllocatedBytes,
            ulong ProcessorCycles);

        private static MeasurementSnapshot CaptureCurrentProcessSnapshot()
        {
            using var process = Process.GetCurrentProcess();
            return new MeasurementSnapshot(
                process.TotalProcessorTime.Ticks,
                GC.GetTotalAllocatedBytes(precise: true),
                ProcessCycles.GetProcessCycleTime());
        }
    }
}

// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

namespace HttpLoad;

public class Statistics
{
    public int Total { get; set; }

    public int Success { get; set; }

    public int Failure { get; set; }

    public TimeSpan TotalProcessorTime { get; set; }

    public long TotalBytesAllocated { get; set; }

    public ulong TotalProcessorCycles { get; set; }

    public TimeSpan ActualDuration { get; set; }

    public ulong? LatencyP50Microseconds { get; set; }

    public ulong? LatencyP90Microseconds { get; set; }

    public ulong? LatencyP95Microseconds { get; set; }

    public ulong? LatencyP99Microseconds { get; set; }

    public ulong? LatencyP999Microseconds { get; set; }

    public ulong? LatencyMaxMicroseconds { get; set; }

    public ulong LatencySamples { get; set; }

    public double SuccessRate()
    {
        if (Total == 0)
        {
            return 0.0;
        }

        return (double)Success / Total;
    }

    public double Throughput(TimeSpan duration)
    {
        if (Total == 0)
        {
            return 0.0;
        }

        return Total / duration.TotalSeconds;
    }

    public double MicrosecondsPerRequest()
    {
        if (Total == 0)
        {
            return 0.0;
        }

        return TotalProcessorTime.TotalMicroseconds / Total;
    }

    public double BytesPerRequest()
    {
        if (Total == 0)
        {
            return 0.0;
        }

        return (double)TotalBytesAllocated / Total;
    }

    public double CyclesPerRequest()
    {
        if (Total == 0)
        {
            return 0.0;
        }

        return (double)TotalProcessorCycles / Total;
    }

    public double ProcessorUsagePercent(int workers)
    {
        if (ActualDuration.TotalSeconds == 0 || workers <= 0)
        {
            return 0.0;
        }

        // Total available CPU time = actual duration * number of workers
        var availableTime = ActualDuration.TotalSeconds * workers;
        var usedTime = TotalProcessorTime.TotalSeconds;

        if (availableTime <= 0)
        {
            return 0.0;
        }

        return (usedTime / availableTime) * 100.0;
    }

    public static Statistics operator +(Statistics a, Statistics b)
    {
        return new Statistics
        {
            Total = a.Total + b.Total,
            Success = a.Success + b.Success,
            Failure = a.Failure + b.Failure,
            TotalProcessorTime = a.TotalProcessorTime + b.TotalProcessorTime,
            TotalBytesAllocated = a.TotalBytesAllocated + b.TotalBytesAllocated,
            TotalProcessorCycles = a.TotalProcessorCycles + b.TotalProcessorCycles,
            ActualDuration = a.ActualDuration > b.ActualDuration ? a.ActualDuration : b.ActualDuration,
            // Percentiles cannot be combined from task-local values. RunScenario
            // replaces them from the shared raw-sample histogram after every task joins.
            LatencyP50Microseconds = null,
            LatencyP90Microseconds = null,
            LatencyP95Microseconds = null,
            LatencyP99Microseconds = null,
            LatencyP999Microseconds = null,
            LatencyMaxMicroseconds = null,
            LatencySamples = 0
        };
    }
}

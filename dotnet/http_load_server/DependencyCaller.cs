// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Buffers;
using System.Diagnostics;
using System.Net;

namespace HttpLoadServer;

/// <summary>Executes the downstream HTTP work for the dependency scenario.</summary>
/// <remarks>
/// One instance is shared by all incoming requests so connection pooling is part of steady-state
/// behavior rather than per-request setup. Calls require HTTP/2, drain each response body, and may
/// open multiple HTTP/2 connections when concurrent fan-out exceeds one connection's capacity.
/// Sequential mode awaits each complete response before starting the next call; parallel mode
/// starts all calls together and awaits every response.
/// </remarks>
public sealed class DependencyCaller : IDisposable
{
    private readonly HttpClient _client;
    private readonly Uri _url;
    private readonly int _calls;
    private readonly DependencyMode _mode;

    public DependencyCaller(string url, int calls, DependencyMode mode)
    {
        _url = new Uri(url, UriKind.Absolute);
        _calls = calls;
        _mode = mode;
        _client = new HttpClient(new SocketsHttpHandler
        {
            AllowAutoRedirect = false,
            EnableMultipleHttp2Connections = true
        })
        {
            DefaultRequestVersion = HttpVersion.Version20,
            DefaultVersionPolicy = HttpVersionPolicy.RequestVersionExact
        };
    }

    public async Task<DependencyOutcome> CallAsync(CancellationToken cancellationToken)
    {
        var started = Stopwatch.GetTimestamp();
        long bytes = 0;

        if (_mode == DependencyMode.Sequential)
        {
            for (var index = 0; index < _calls; index++)
            {
                bytes += await CallOnceAsync(cancellationToken);
            }
        }
        else
        {
            var calls = Enumerable.Range(0, _calls)
                .Select(_ => CallOnceAsync(cancellationToken));
            bytes = (await Task.WhenAll(calls)).Sum();
        }

        return new DependencyOutcome(
            _calls,
            _mode.ToString().ToLowerInvariant(),
            bytes,
            Stopwatch.GetElapsedTime(started).TotalMicroseconds);
    }

    private async Task<long> CallOnceAsync(CancellationToken cancellationToken)
    {
        using var response = await _client.GetAsync(
            _url,
            HttpCompletionOption.ResponseHeadersRead,
            cancellationToken);
        response.EnsureSuccessStatusCode();
        await using var body = await response.Content.ReadAsStreamAsync(cancellationToken);
        var buffer = ArrayPool<byte>.Shared.Rent(8192);
        long bytes = 0;
        try
        {
            int read;
            while ((read = await body.ReadAsync(buffer, cancellationToken)) > 0)
            {
                bytes += read;
            }
        }
        finally
        {
            ArrayPool<byte>.Shared.Return(buffer);
        }

        return bytes;
    }

    public void Dispose() => _client.Dispose();
}

public sealed record DependencyOutcome(
    int Calls,
    string Mode,
    long DownstreamBytes,
    double DownstreamMicros);

// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Buffers;
using System.Net.Quic;
using System.Text.Json;
using HttpLoadServer;
using HttpLoadModels;
using Microsoft.AspNetCore.Server.HttpSys;
using Microsoft.AspNetCore.Server.Kestrel.Core;
using Microsoft.Extensions.Options;
using BadHttpRequestException = Microsoft.AspNetCore.Http.BadHttpRequestException;

CommandLineArgs cmdArgs;
try
{
    cmdArgs = CommandLineArgs.Parse(args);
}
catch (ArgumentException error)
{
    Console.Error.WriteLine(error.Message);
    return 1;
}

if (cmdArgs.ServingLayer == ServingLayer.HttpSys && !OperatingSystem.IsWindows())
{
    Console.Error.WriteLine("--serving-layer httpsys requires Windows");
    return 1;
}

if (cmdArgs.Http3 && !cmdArgs.UseTls)
{
    Console.Error.WriteLine("--http3 requires --tls because HTTP/3 is transported over QUIC with TLS.");
    return 1;
}

if (cmdArgs.Http3 && !QuicListener.IsSupported)
{
    Console.Error.WriteLine("--http3 is unavailable because this host does not provide a supported QUIC implementation.");
    return 1;
}

const int MaxTransformBodyBytes = 8 * 1024 * 1024;

// Pre-serialize JSON sample data for caching. The load client deserializes this response
// into a snake_case model, so property names are emitted in snake_case to match.
var sampleLog = SampleData.CreateSampleAccessLog();
var jsonOptions = new JsonSerializerOptions
{
    PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower
};
var jsonBytes = JsonSerializer.SerializeToUtf8Bytes(sampleLog, jsonOptions);
using var dependency = cmdArgs.Dependency is null
    ? null
    : new DependencyCaller(cmdArgs.Dependency, cmdArgs.DependencyCalls, cmdArgs.DependencyMode);
var servingLayer = cmdArgs.ServingLayer.ConfigurationName();
var measurement = new MeasurementControl(cmdArgs.Processors, cmdArgs.ServingLayer);
var listenerUrl = ServerHosting.ListenerUrl(cmdArgs);

var builder = WebApplication.CreateBuilder(args);

// Suppress default logging - only show warnings and errors
builder.Logging.ClearProviders();
builder.Logging.AddConsole();
builder.Logging.SetMinimumLevel(LogLevel.Warning);

ServerHosting.Configure(builder, cmdArgs);

int ReportHttpSysFailure(Exception error)
{
    Console.Error.WriteLine($"HTTP.sys could not start on {listenerUrl}: {error.Message}");
    Console.Error.WriteLine("Check the Windows URL reservation and whether another server owns this prefix.");
    if (cmdArgs.UseTls)
    {
        Console.Error.WriteLine("HTTPS requires an existing Windows certificate binding for this host/IP and port.");
        Console.Error.WriteLine("Inspect bindings with: netsh http show sslcert");
    }
    return 1;
}

await using var app = builder.Build();

Console.WriteLine($"CommandLineArgs {{");
Console.WriteLine($"    ServingLayer: {servingLayer},");
if (cmdArgs.ServingLayer == ServingLayer.HttpSys)
{
    Console.WriteLine($"    Hostname: {cmdArgs.Hostname},");
}
Console.WriteLine($"    Port: {cmdArgs.Port},");
Console.WriteLine($"    UseTls: {cmdArgs.UseTls},");
Console.WriteLine($"    Http3: {cmdArgs.Http3},");
Console.WriteLine($"    LogicalLatency: {cmdArgs.LogicalLatency?.ToString() ?? "None"},");
Console.WriteLine($"    Dependency: {cmdArgs.Dependency ?? "None"},");
Console.WriteLine($"    DependencyCalls: {cmdArgs.DependencyCalls},");
Console.WriteLine($"    DependencyMode: {cmdArgs.DependencyMode},");
Console.WriteLine($"    Processors: {cmdArgs.Processors}");
Console.WriteLine($"}}");

async Task ApplyLogicalLatency()
{
    if (cmdArgs.LogicalLatency.HasValue)
    {
        // Apply some randomness to the latency, range from 0.8x to 1.2x
        var jitter = 0.8 + Random.Shared.NextDouble() * 0.4;
        var adjustedLatency = TimeSpan.FromMilliseconds(cmdArgs.LogicalLatency.Value * jitter);
        await Task.Delay(adjustedLatency);
    }
}

void ApplyJsonHeaders(HttpResponse response)
{
    response.ContentType = Constants.ContentTypeJson;
    response.Headers.CacheControl = Constants.CacheControlValue;
    response.Headers["traceparent"] = Constants.TraceparentValue;
    response.Headers.Authorization = Constants.AadTokenValue;
    response.Headers.UserAgent = Constants.UserAgentValue;
}

async Task<byte[]> ReadBoundedBody(HttpRequest request)
{
    if (request.ContentLength > MaxTransformBodyBytes)
    {
        throw new BadHttpRequestException("Request body is too large", StatusCodes.Status413PayloadTooLarge);
    }

    await using var collected = new MemoryStream();
    var buffer = ArrayPool<byte>.Shared.Rent(81920);
    try
    {
        while (true)
        {
            var read = await request.Body.ReadAsync(buffer, request.HttpContext.RequestAborted);
            if (read == 0)
            {
                return collected.ToArray();
            }

            if (collected.Length + read > MaxTransformBodyBytes)
            {
                throw new BadHttpRequestException("Request body is too large", StatusCodes.Status413PayloadTooLarge);
            }

            await collected.WriteAsync(buffer.AsMemory(0, read), request.HttpContext.RequestAborted);
        }
    }
    finally
    {
        ArrayPool<byte>.Shared.Return(buffer);
    }
}

app.Use(async (context, next) =>
{
    await next(context);

    if (!context.Request.Path.StartsWithSegments("/control"))
    {
        measurement.CountRequest();
    }
});

app.MapGet("/hello-world", async () =>
{
    await ApplyLogicalLatency();
    return "Hello World!";
});

async Task HandleRequestResponse(HttpContext context, ResponseLength responseLength)
{
    await ApplyLogicalLatency();

    await context.Request.Body.CopyToAsync(Stream.Null);

    context.Response.StatusCode = 200;
    context.Response.ContentType = Constants.ContentTypeValue;
    context.Response.Headers.CacheControl = Constants.CacheControlValue;
    context.Response.Headers["traceparent"] = Constants.TraceparentValue;
    context.Response.Headers.Authorization = Constants.AadTokenValue;
    context.Response.Headers.UserAgent = Constants.UserAgentValue;

    context.Response.ContentLength = responseLength switch
    {
        ResponseLength.Declared => Constants.ResponseBodyLength,
        ResponseLength.Unknown => null,
        _ => throw new ArgumentOutOfRangeException(nameof(responseLength))
    };

    // A declared body is written in one piece, as a typical handler does; an undeclared one
    // streams chunks.
    if (responseLength == ResponseLength.Declared)
    {
        await context.Response.Body.WriteAsync(Constants.ResponseBody);
        return;
    }

    for (int i = 0; i < Constants.ResponseChunkCount; i++)
    {
        await context.Response.Body.WriteAsync(Constants.ResponseChunk);
    }
}

app.MapPost("/request-response", context =>
    HandleRequestResponse(context, ResponseLength.Declared));
app.MapPost("/request-response-streaming", context =>
    HandleRequestResponse(context, ResponseLength.Unknown));

app.MapMethods("/json", new[] { "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS" },
    async (HttpContext context) =>
{
    await ApplyLogicalLatency();

    await context.Request.Body.CopyToAsync(Stream.Null);

    context.Response.StatusCode = 200;
    context.Response.ContentType = Constants.ContentTypeJson;
    context.Response.Headers.CacheControl = Constants.CacheControlValue;
    context.Response.Headers["traceparent"] = Constants.TraceparentValue;
    context.Response.Headers.Authorization = Constants.AadTokenValue;
    context.Response.Headers.UserAgent = Constants.UserAgentValue;

    // Return pre-serialized JSON
    await context.Response.Body.WriteAsync(jsonBytes);
});

app.MapGet("/techempower/json", async (HttpContext context) =>
{
    var body = JsonSerializer.SerializeToUtf8Bytes(
        new { message = "Hello, World!" },
        jsonOptions);
    context.Response.ContentType = Constants.ContentTypeJson;
    context.Response.Headers.Server = "http_load_server_dotnet";
    await context.Response.Body.WriteAsync(body, context.RequestAborted);
});

app.MapPost("/json-transform", async (HttpContext context) =>
{
    try
    {
        await ApplyLogicalLatency();

        var body = await ReadBoundedBody(context.Request);
        var log = JsonSerializer.Deserialize<AccessLog>(body, jsonOptions)
            ?? throw new BadHttpRequestException("Request body is not a valid access log");

        if (log.Tags is not { Length: 24 } || log.Cookies is not { Length: 24 })
        {
            throw new BadHttpRequestException("Access logs require exactly 24 tags and 24 cookies");
        }

        log.Status = 200;
        if (log.DurationMs < uint.MaxValue)
        {
            log.DurationMs++;
        }
        log.Tags[0] = "transformed";

        ApplyJsonHeaders(context.Response);
        await JsonSerializer.SerializeAsync(
            context.Response.Body,
            log,
            jsonOptions,
            context.RequestAborted);
    }
    catch (BadHttpRequestException error)
    {
        context.Response.StatusCode = error.StatusCode;
        await context.Response.WriteAsync(error.Message, context.RequestAborted);
    }
    catch (JsonException error)
    {
        context.Response.StatusCode = StatusCodes.Status400BadRequest;
        await context.Response.WriteAsync(error.Message, context.RequestAborted);
    }
});

app.MapGet("/dependency", async (HttpContext context) =>
{
    if (dependency is null)
    {
        return Results.Text(
            "no downstream service configured; start the server with --dependency <url>",
            statusCode: StatusCodes.Status503ServiceUnavailable);
    }

    try
    {
        var outcome = await dependency.CallAsync(context.RequestAborted);
        return Results.Json(outcome, jsonOptions);
    }
    catch (Exception error) when (error is HttpRequestException or TaskCanceledException)
    {
        return Results.Text(
            $"downstream call failed: {error.Message}",
            statusCode: StatusCodes.Status502BadGateway);
    }
});

app.MapPost("/control/start", () => Results.Json(measurement.Start()));
app.MapPost("/control/end", () => measurement.End() is { } report
    ? Results.Json(report)
    : Results.Text(
        "no measurement window is armed; call /control/start first",
        statusCode: StatusCodes.Status409Conflict));

try
{
    await app.StartAsync();
}
catch (HttpSysException error) when (cmdArgs.ServingLayer == ServingLayer.HttpSys)
{
    return ReportHttpSysFailure(error);
}
catch (IOException error) when (cmdArgs.ServingLayer == ServingLayer.HttpSys)
{
    return ReportHttpSysFailure(error);
}

if (cmdArgs.ServingLayer == ServingLayer.HttpSys)
{
    Console.WriteLine($"Listening on {listenerUrl}");
    var options = app.Services.GetRequiredService<IOptions<HttpSysOptions>>().Value;
    Console.WriteLine($"HTTP.sys options: RequestQueueMode={options.RequestQueueMode}, RequestQueueName={options.RequestQueueName ?? "anonymous"}, RequestQueueLimit={options.RequestQueueLimit}, MaxAccepts={options.MaxAccepts}");
    Console.WriteLine($"HTTP.sys limits: MaxConnections={options.MaxConnections?.ToString() ?? "machine-wide"}, MaxRequestBodySize={options.MaxRequestBodySize?.ToString() ?? "unlimited"}, Http503Verbosity={options.Http503Verbosity}, EnableKernelResponseBuffering={options.EnableKernelResponseBuffering}");
    Console.WriteLine("HTTP.sys HTTP/2 stream limits and TLS settings are controlled by Windows.");
    Console.WriteLine("HTTP.sys measurement covers application-process CPU, not total kernel HTTP.sys cost; process affinity does not constrain kernel HTTP.sys work.");
}
else
{
    foreach (var url in app.Urls)
    {
        Console.WriteLine($"Listening on {url}");
    }
    var limits = app.Services.GetRequiredService<IOptions<KestrelServerOptions>>().Value.Limits;
    Console.WriteLine($"Kestrel limits: Http2.MaxStreamsPerConnection={limits.Http2.MaxStreamsPerConnection}, MaxConcurrentConnections={limits.MaxConcurrentConnections?.ToString() ?? "unlimited"}, MaxRequestBodySize={limits.MaxRequestBodySize?.ToString() ?? "unlimited"}");
}
Console.WriteLine($"HTTP protocols: {(cmdArgs.Http3 ? "HTTP/3 only" : cmdArgs.UseTls
    ? "HTTP/1.1 and HTTP/2 via ALPN (subject to platform support)"
    : cmdArgs.ServingLayer == ServingLayer.HttpSys ? "HTTP/1.1 only (HTTP/2 requires TLS)" : "HTTP/2 only (h2c)")}");
if (cmdArgs.ServingLayer == ServingLayer.HttpSys && cmdArgs.UseTls)
{
    Console.WriteLine("HTTP.sys uses the existing Windows certificate binding; clients must require the exact requested HTTP version.");
    Console.WriteLine("Missing bindings can fail during TLS negotiation after startup; inspect with: netsh http show sslcert");
}

await app.WaitForShutdownAsync();

return 0;

/// <summary>
/// Selects whether a response declares the size of its streamed body.
/// </summary>
internal enum ResponseLength
{
    Declared,
    Unknown
}

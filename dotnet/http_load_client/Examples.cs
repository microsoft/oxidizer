// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Net;
using System.Net.Http.Headers;
using System.Text;
using System.Text.Json;
using HttpLoadModels;

namespace HttpLoad;

public interface IExample
{
    string Path { get; }

    Task RunAsync(HttpClient client, Uri endpoint);
}

public class HelloWorldExample : IExample
{
    public string Path => "/hello-world";

    public async Task RunAsync(HttpClient client, Uri endpoint)
    {
        await client.GetByteArrayAsync(endpoint);
    }
}

/// Executes the shared request-response workload with selectable body framing.
public abstract class RequestResponseExampleBase : IExample
{
    protected static readonly byte[] RequestBody = new byte[10 * 1024];
    private readonly string _userAgent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0";
    private readonly string _authorization = "Bearer XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX";
    private readonly MediaTypeHeaderValue _contentType = MediaTypeHeaderValue.Parse("application/octet-stream");

    public abstract string Path { get; }

    protected abstract HttpContent CreateRequestContent();

    public async Task RunAsync(HttpClient client, Uri endpoint)
    {
        using var requestContent = CreateRequestContent();
        using var requestMessage = new HttpRequestMessage(HttpMethod.Post, endpoint)
        {
            Content = requestContent,
            Version = client.DefaultRequestVersion,
            VersionPolicy = client.DefaultVersionPolicy,
        };

        requestMessage.Content.Headers.ContentType = _contentType;
        requestMessage.Headers.TryAddWithoutValidation("User-Agent", _userAgent);
        requestMessage.Headers.TryAddWithoutValidation("Authorization", _authorization);
        requestMessage.Headers.TryAddWithoutValidation("traceparent", "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
        requestMessage.Headers.TryAddWithoutValidation("Accept-Language", "en-US,en;q=0.9,cs;q=0.8,cy;q=0.7");

        using var response = await client.SendAsync(requestMessage);

        response.EnsureSuccessStatusCode();
        response.Headers.Count();

        await response.Content.ReadAsByteArrayAsync();
    }
}

/// Sends an in-memory request body with its length declared in advance.
public sealed class RequestResponseExample : RequestResponseExampleBase
{
    public override string Path => "/request-response";

    protected override HttpContent CreateRequestContent() => new ByteArrayContent(RequestBody);
}

/// Sends the same request body through an unknown-length stream.
public sealed class RequestResponseStreamingExample : RequestResponseExampleBase
{
    public override string Path => "/request-response-streaming";

    protected override HttpContent CreateRequestContent() => new StreamingByteArrayContent(RequestBody);
}

public class JsonExample : IExample
{
    // The JSON wire contract is snake_case, matching the Rust models the load servers use.
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower
    };

    private readonly AccessLog _sampleLog = SampleData.CreateSampleAccessLog();
    private readonly string _userAgent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0";
    private readonly string _authorization = "Bearer XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX";
    private readonly MediaTypeHeaderValue _contentType = MediaTypeHeaderValue.Parse("application/json");

    public string Path => "/json";

    public async Task RunAsync(HttpClient client, Uri endpoint)
    {
        var jsonContent = JsonSerializer.Serialize(_sampleLog, JsonOptions);

        using var requestMessage = new HttpRequestMessage(HttpMethod.Post, endpoint)
        {
            Content = new StringContent(jsonContent, Encoding.UTF8, "application/json"),
            Version = client.DefaultRequestVersion,
            VersionPolicy = client.DefaultVersionPolicy,
        };

        requestMessage.Headers.TryAddWithoutValidation("User-Agent", _userAgent);
        requestMessage.Headers.TryAddWithoutValidation("Authorization", _authorization);
        requestMessage.Headers.TryAddWithoutValidation("traceparent", "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
        requestMessage.Headers.TryAddWithoutValidation("Accept-Language", "en-US,en;q=0.9,cs;q=0.8,cy;q=0.7");

        using var response = await client.SendAsync(requestMessage);

        response.EnsureSuccessStatusCode();
        response.Headers.Count();

        var responseBody = await response.Content.ReadAsStringAsync();
        _ = JsonSerializer.Deserialize<AccessLog>(responseBody, JsonOptions)
            ?? throw new JsonException("The /json response must contain an access-log object.");
    }
}

/// Streams reusable bytes while deliberately withholding their total length.
internal sealed class StreamingByteArrayContent(byte[] content) : HttpContent
{
    private readonly ReadOnlyMemory<byte> _content = content;

    protected override Task SerializeToStreamAsync(Stream stream, TransportContext? context)
        => stream.WriteAsync(_content).AsTask();

    protected override Task SerializeToStreamAsync(
        Stream stream,
        TransportContext? context,
        CancellationToken cancellationToken)
        => stream.WriteAsync(_content, cancellationToken).AsTask();

    protected override bool TryComputeLength(out long length)
    {
        length = 0;
        return false;
    }
}

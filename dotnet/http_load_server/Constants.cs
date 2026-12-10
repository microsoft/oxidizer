// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

namespace HttpLoadServer;

public static class Constants
{
    public const int DefaultPort = 8080;

    // Moderate chunks exercise repeated body writes on the streaming route without dominating
    // handler overhead.
    public const int ResponseChunkSize = 1024 * 3;
    // A short sequence keeps the streaming framing observable in each response.
    public const int ResponseChunkCount = 3;
    public const int ResponseBodyLength = ResponseChunkSize * ResponseChunkCount;
    public static readonly byte[] ResponseChunk = new byte[ResponseChunkSize];
    public static readonly byte[] ResponseBody = new byte[ResponseBodyLength];

    // Authorization header - Bearer token with 1024 'X' characters
    public static readonly string AadTokenValue = "Bearer " + new string('X', 1024);

    public const string ContentTypeValue = "application/octet-stream";
    public const string ContentTypeJson = "application/json";
    public const string CacheControlValue = "no-cache";
    public const string TraceparentValue = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    public const string UserAgentValue = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0";
}

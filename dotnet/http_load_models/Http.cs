// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

namespace HttpLoadModels;

public class Http
{
    public required string Scheme { get; set; } // "http" | "https"
    public required string Protocol { get; set; } // "HTTP/1.1" | "HTTP/2"
    public required string RequestId { get; set; }
    public required string ContentType { get; set; }
    public required string Accept { get; set; }
    public required string CacheControl { get; set; }
    public required string Etag { get; set; }
}

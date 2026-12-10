// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

namespace HttpLoadModels;

public class AccessLog
{
    public required string Id { get; set; }
    public required string Ts { get; set; } // ISO-8601
    public required ushort Status { get; set; }
    public required uint DurationMs { get; set; }
    public required string SrcIp { get; set; }
    public required string Method { get; set; }
    public required string Path { get; set; }
    public required string Query { get; set; }
    public required string Referer { get; set; }
    public required string UserAgent { get; set; }

    public required Client Client { get; set; }
    public required Geo Geo { get; set; }
    public required Http Http { get; set; }

    public required string[] Tags { get; set; }
    public required string[] Cookies { get; set; }

    public required string PayloadLarge { get; set; }
    public required string NotesLarge { get; set; }
}

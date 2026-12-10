// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

namespace HttpLoadModels;

public class Client
{
    public required string CustomerId { get; set; }
    public required string SessionId { get; set; }
    public required string Device { get; set; }
    public required string Os { get; set; }
    public required string AppVersion { get; set; }
    public required string Locale { get; set; }
}

// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

namespace HttpLoadModels;

public class Geo
{
    public required string Country { get; set; }
    public required string Region { get; set; }
    public required string City { get; set; }
    public required string Timezone { get; set; }
    public required double[] Coords { get; set; } // [lat, lon]
}

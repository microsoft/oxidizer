// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Net;

namespace HttpLoadServer;

/// <summary>
/// Immutable command-line configuration for one server process.
/// </summary>
internal sealed class CommandLineArgs
{
    public int Port { get; private set; } = Constants.DefaultPort;
    public ServingLayer ServingLayer { get; private set; } = ServingLayer.Kestrel;
    public string Hostname { get; private set; } = "localhost";
    public bool UseTls { get; private set; }
    public bool Http3 { get; private set; }
    public int? LogicalLatency { get; private set; }
    public string? Dependency { get; private set; }
    public int DependencyCalls { get; private set; } = 1;
    public DependencyMode DependencyMode { get; private set; }
    public int Processors { get; private set; } = Environment.ProcessorCount;
    public int? MaxReceives { get; private set; }
    public int? RequestQueueLimit { get; private set; }

    public static CommandLineArgs Parse(string[] args)
    {
        var result = new CommandLineArgs();
        var hostnameSpecified = false;

        for (var index = 0; index < args.Length; index++)
        {
            var argument = args[index];
            switch (argument)
            {
                case "--serving-layer":
                    result.ServingLayer = ParseServingLayer(NextValue(args, ref index, argument));
                    break;
                case "--hostname":
                    result.Hostname = ParseHostname(NextValue(args, ref index, argument));
                    hostnameSpecified = true;
                    break;
                case "--port" or "-p":
                    result.Port = ParsePort(NextValue(args, ref index, argument), argument);
                    break;
                case "--tls":
                    result.UseTls = true;
                    break;
                case "--http3":
                    result.Http3 = true;
                    break;
                case "--logical-latency":
                    result.LogicalLatency = ParseNonNegativeInt(NextValue(args, ref index, argument), argument);
                    break;
                case "--dependency":
                    result.Dependency = NextValue(args, ref index, argument);
                    break;
                case "--dependency-calls":
                    result.DependencyCalls = ParsePositiveInt(NextValue(args, ref index, argument), argument);
                    break;
                case "--dependency-mode":
                    result.DependencyMode = ParseDependencyMode(NextValue(args, ref index, argument));
                    break;
                case "--processors":
                    result.Processors = ParsePositiveInt(NextValue(args, ref index, argument), argument);
                    break;
                case "--max-receives":
                    result.MaxReceives = ParsePositiveInt(NextValue(args, ref index, argument), argument);
                    break;
                case "--request-queue-limit":
                    result.RequestQueueLimit = ParsePositiveInt(NextValue(args, ref index, argument), argument);
                    break;
                case "--help" or "-h":
                    PrintHelp();
                    Environment.Exit(0);
                    break;
                default:
                    throw new ArgumentException($"Unknown argument: {argument}");
            }
        }

        if (hostnameSpecified && result.ServingLayer != ServingLayer.HttpSys)
        {
            throw new ArgumentException("--hostname is only supported with --serving-layer httpsys");
        }

        if (result.MaxReceives.HasValue && result.ServingLayer != ServingLayer.HttpSys)
        {
            throw new ArgumentException("--max-receives is only supported with --serving-layer httpsys");
        }

        if (result.RequestQueueLimit.HasValue && result.ServingLayer != ServingLayer.HttpSys)
        {
            throw new ArgumentException("--request-queue-limit is only supported with --serving-layer httpsys");
        }

        if (result.ServingLayer == ServingLayer.HttpSys && result.Port == 0)
        {
            throw new ArgumentException("--port must be between 1 and 65535 for HTTP.sys");
        }

        if (result.ServingLayer == ServingLayer.HttpSys && result.Http3)
        {
            throw new ArgumentException("--http3 is only supported with --serving-layer kestrel");
        }

        return result;
    }

    private static string NextValue(string[] args, ref int index, string argument)
    {
        if (++index >= args.Length)
        {
            throw new ArgumentException($"Missing value for {argument}");
        }

        return args[index];
    }

    private static int ParsePositiveInt(string value, string argument)
    {
        var parsed = ParseNonNegativeInt(value, argument);
        return parsed > 0 ? parsed : throw new ArgumentException($"{argument} must be greater than zero");
    }

    private static int ParsePort(string value, string argument)
    {
        var parsed = ParseNonNegativeInt(value, argument);
        return parsed <= ushort.MaxValue
            ? parsed
            : throw new ArgumentException($"{argument} must be between 0 and {ushort.MaxValue}");
    }

    private static int ParseNonNegativeInt(string value, string argument) =>
        int.TryParse(value, out var parsed) && parsed >= 0
            ? parsed
            : throw new ArgumentException($"{argument} must be a non-negative integer");

    private static DependencyMode ParseDependencyMode(string value) =>
        value.ToLowerInvariant() switch
        {
            "sequential" => DependencyMode.Sequential,
            "parallel" => DependencyMode.Parallel,
            _ => throw new ArgumentException("--dependency-mode must be sequential or parallel")
        };

    private static ServingLayer ParseServingLayer(string value) =>
        value.ToLowerInvariant() switch
        {
            "kestrel" => ServingLayer.Kestrel,
            "httpsys" => ServingLayer.HttpSys,
            _ => throw new ArgumentException("--serving-layer must be kestrel or httpsys")
        };

    private static string ParseHostname(string value)
    {
        if (Uri.CheckHostName(value) is not (UriHostNameType.Dns or UriHostNameType.IPv4 or UriHostNameType.IPv6) ||
            value.Any(char.IsWhiteSpace) || value.IndexOfAny(['*', '+', '/', '\\', '?', '#', '@', '%']) >= 0)
        {
            throw new ArgumentException("--hostname must be an explicit DNS name or IP address, without a scheme, port, path, or wildcard");
        }

        if (IPAddress.TryParse(value, out var address) &&
            (address.Equals(IPAddress.Any) || address.Equals(IPAddress.IPv6Any)))
        {
            throw new ArgumentException("--hostname must be an explicit host, not an unspecified IP address");
        }

        if (!Uri.TryCreate(new UriBuilder("http", value, 80, "/").ToString(), UriKind.Absolute, out _))
        {
            throw new ArgumentException("--hostname cannot form a valid HTTP.sys URL prefix");
        }

        return value;
    }

    private static void PrintHelp() => Console.WriteLine("""
        HTTP load testing server

                    --serving-layer <kestrel|httpsys>      Hosting backend (default: kestrel; httpsys requires Windows).
                    --hostname <host-or-IP>               HTTP.sys prefix host (default: localhost); not valid for Kestrel.
                    --port, -p <port>                     Listener port (default: 8080; HTTP.sys requires a nonzero port).
                    --tls                                 Enable HTTPS; HTTP/2 requires ALPN and platform support.
                                                          Kestrel uses its development certificate; HTTP.sys requires
                                                          an existing Windows certificate binding (netsh http show sslcert).
                                                          Cleartext: Kestrel HTTP/2 only (h2c), HTTP.sys HTTP/1.1.
                    --http3                               Serve HTTP/3 exclusively (requires --tls and Kestrel).
                    --logical-latency <milliseconds>      Add 0.8x-1.2x jittered handler delay (default: none).
                    --dependency <url>                    Exact HTTP/2 downstream URL for /dependency.
                    --dependency-calls <count>            Calls per dependency request (default: 1, must be positive).
                    --dependency-mode <sequential|parallel>
                                                                                                Start calls in a chain or concurrently (default: sequential).
                    --processors <count>                  Processor budget for utilization (default: process capacity).
                    --max-receives <count>                HTTP.sys MaxAccepts (default: 5 per processor); httpsys only.
                    --request-queue-limit <count>         HTTP.sys RequestQueueLimit (default: 1000); httpsys only.
        """);
}

public enum ServingLayer
{
    Kestrel,
    HttpSys
}

/// <summary>
/// Determines whether downstream requests overlap.
/// </summary>
public enum DependencyMode
{
    Sequential,
    Parallel
}

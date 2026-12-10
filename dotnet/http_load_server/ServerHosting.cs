// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Net;
using Microsoft.AspNetCore.Server.Kestrel.Core;
using HttpSysAuthenticationSchemes = Microsoft.AspNetCore.Server.HttpSys.AuthenticationSchemes;

namespace HttpLoadServer;

/// <summary>Selects the server and listener without starting them.</summary>
internal static class ServerHosting
{
    // Keep the connection's stream capacity above the shared experiment's concurrency.
    private const int MaxStreamsPerConnection = 8_000;

    /// <summary>Configures the selected server; binding occurs when the application starts.</summary>
    public static void Configure(WebApplicationBuilder builder, CommandLineArgs args)
    {
        switch (args.ServingLayer)
        {
            case ServingLayer.Kestrel:
                if (args.Http3)
                {
#pragma warning disable CA2252 // Kestrel's supported HTTP/3 transport tuning API is marked preview.
                    builder.WebHost.UseQuic(options =>
                    {
                        options.MaxBidirectionalStreamCount = MaxStreamsPerConnection;
                    });
#pragma warning restore CA2252
                }

                builder.WebHost.ConfigureKestrel(options =>
                {
                    options.Limits.Http2.MaxStreamsPerConnection = MaxStreamsPerConnection;
                    // Mixed cleartext protocols select HTTP/1.1 without ALPN, so h2c must be HTTP/2 only.
                    var protocols = args.Http3
                        ? HttpProtocols.Http3
                        : args.UseTls ? HttpProtocols.Http1AndHttp2 : HttpProtocols.Http2;
                    options.Listen(IPAddress.Any, args.Port, listener =>
                    {
                        listener.Protocols = protocols;
                        if (args.UseTls)
                        {
                            listener.UseHttps();
                        }
                    });
                });
                break;
            case ServingLayer.HttpSys:
                if (!OperatingSystem.IsWindows())
                {
                    throw new PlatformNotSupportedException("--serving-layer httpsys requires Windows");
                }

                var prefix = ListenerUrl(args);
                // Keep the queue and connection defaults, and the accept default, unless
                // --request-queue-limit or --max-receives is set; startup reports their values.
                builder.WebHost.UseHttpSys(options =>
                {
                    options.Authentication.Schemes = HttpSysAuthenticationSchemes.None;
                    options.Authentication.AllowAnonymous = true;
                    // Cached kernel responses would bypass the handlers and request counters.
                    options.EnableResponseCaching = false;
                    options.UrlPrefixes.Add(prefix);
                    if (args.MaxReceives is { } maxReceives)
                    {
                        options.MaxAccepts = maxReceives;
                    }

                    if (args.RequestQueueLimit is { } requestQueueLimit)
                    {
                        options.RequestQueueLimit = requestQueueLimit;
                    }
                });
                break;
            default:
                throw new ArgumentOutOfRangeException(nameof(args.ServingLayer), args.ServingLayer, "Unsupported serving layer");
        }
    }

    /// <summary>Returns the requested listener URL, including its explicit port.</summary>
    public static string ListenerUrl(CommandLineArgs args)
    {
        var hostname = args.ServingLayer switch
        {
            ServingLayer.Kestrel => "0.0.0.0",
            ServingLayer.HttpSys => args.Hostname,
            _ => throw new ArgumentOutOfRangeException(nameof(args.ServingLayer), args.ServingLayer, "Unsupported serving layer")
        };
        return new UriBuilder(args.UseTls ? "https" : "http", hostname, args.Port, "/").ToString();
    }

    /// <summary>Returns the stable name used in measurement reports and command output.</summary>
    public static string ConfigurationName(this ServingLayer servingLayer) =>
        servingLayer switch
        {
            ServingLayer.Kestrel => "kestrel",
            ServingLayer.HttpSys => "httpsys",
            _ => throw new ArgumentOutOfRangeException(nameof(servingLayer), servingLayer, "Unsupported serving layer")
        };
}

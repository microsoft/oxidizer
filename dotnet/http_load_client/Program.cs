// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.CommandLine;
using System.ComponentModel;
using System.Globalization;
using System.Net;
using System.Net.Quic;

namespace HttpLoad;

public class Program
{
    public static async Task<int> Main(string[] args)
    {
        var serverArgument = new Argument<string>(
            name: "server",
            description: "Server URL to generate load against");

        var durationOption = new Option<int?>(
            "--duration",
            getDefaultValue: () => null,
            description: "The duration of the load in seconds (mutually exclusive with --requests-per-task)");

        var requestsPerTaskOption = new Option<int?>(
            "--requests-per-task",
            getDefaultValue: () => null,
            description: "Number of requests each concurrent task should execute (task = workers x concurrency, mutually exclusive with --duration)");

        var warmupOption = new Option<int>(
            "--warmup",
            getDefaultValue: () => 5,
            description: "Warmup duration in seconds");

        var workersOption = new Option<int>(
            "--workers",
            getDefaultValue: () => 1,
            description: "Number of concurrent workers");
        workersOption.AddAlias("-w");

        var concurrencyOption = new Option<int>(
            "--concurrency",
            getDefaultValue: () => 1,
            description: "Number of concurrent requests per worker");
        concurrencyOption.AddAlias("-c");

        var clientSharingOption = new Option<ClientSharing>(
                "--client-sharing",
                parseArgument: result =>
                {
                    if (result.Tokens.Count == 0)
                    {
                        return ClientSharing.Shared;
                    }

                    var value = result.Tokens.Single().Value;
                    return value.ToLowerInvariant() switch
                    {
                        "shared" => ClientSharing.Shared,
                        "per-worker" => ClientSharing.PerWorker,
                        "perworker" => ClientSharing.PerWorker,
                        _ => throw new ArgumentException($"Invalid client sharing value: {value}")
                    };
                },
                description: "Defines how clients are shared across workers (shared or per-worker)")
        {
            Arity = ArgumentArity.ZeroOrOne
        };
        clientSharingOption.SetDefaultValue(ClientSharing.Shared);

        var protocolOption = new Option<string>(
            "--protocol",
            getDefaultValue: () => "http2",
            description: "HTTP protocol version to use (http1, http2, or http3)");

        var scenarioIdOption = new Option<string>(
            "--scenario-id",
            getDefaultValue: () => "",
            description: "Scenario identifier for grouping test runs (optional)");

        var pipelineOption = new Option<string>(
            "--pipeline",
            getDefaultValue: () => "minimal",
            description: "Request pipeline mode; only 'minimal' is supported");

        var exampleOption = new Option<Example>(
            "--example",
            parseArgument: result =>
            {
                if (result.Tokens.Count == 0)
                {
                    return Example.HelloWorld;
                }

                var value = result.Tokens.Single().Value;
                return value.ToLowerInvariant() switch
                {
                    "hello-world" => Example.HelloWorld,
                    "helloworld" => Example.HelloWorld,
                    "request-response" => Example.RequestResponse,
                    "requestresponse" => Example.RequestResponse,
                    "request-response-streaming" => Example.RequestResponseStreaming,
                    "requestresponsestreaming" => Example.RequestResponseStreaming,
                    "json" => Example.Json,
                    _ => throw new ArgumentException($"Invalid example value: {value}")
                };
            },
            description: "The example to run")
        {
            Arity = ArgumentArity.ZeroOrOne
        };
        exampleOption.SetDefaultValue(Example.HelloWorld);

        var outputOption = new Option<OutputFormat>(
            "--output",
            parseArgument: result =>
            {
                if (result.Tokens.Count == 0)
                {
                    return OutputFormat.Text;
                }

                var value = result.Tokens.Single().Value;
                return value.ToLowerInvariant() switch
                {
                    "text" => OutputFormat.Text,
                    "csv" => OutputFormat.Csv,
                    _ => throw new ArgumentException($"Invalid output format: {value}")
                };
            },
            description: "Output format for test results")
        {
            Arity = ArgumentArity.ZeroOrOne
        };
        outputOption.SetDefaultValue(OutputFormat.Text);
        outputOption.AddAlias("-o");

        var compressionOption = new Option<ResponseCompression>(
            "--compression",
            parseArgument: result =>
            {
                if (result.Tokens.Count == 0)
                {
                    return ResponseCompression.None;
                }

                var value = result.Tokens.Single().Value;
                return value.ToLowerInvariant() switch
                {
                    "none" => ResponseCompression.None,
                    "gzip" => ResponseCompression.Gzip,
                    "deflate" => ResponseCompression.Deflate,
                    _ => throw new ArgumentException($"Invalid compression value: {value}")
                };
            },
            description: "Response compression mode (none, gzip, deflate)")
        {
            Arity = ArgumentArity.ZeroOrOne
        };
        compressionOption.SetDefaultValue(ResponseCompression.None);

        var csvOutputOption = new Option<string?>(
            "--csv-output",
            getDefaultValue: () => null,
            description: "Path to CSV file for output (appends if file exists, creates with header if not)");

        var rootCommand = new RootCommand("Executes HTTP load tests to a particular URL using different HTTP clients");
        rootCommand.AddArgument(serverArgument);
        rootCommand.AddOption(durationOption);
        rootCommand.AddOption(requestsPerTaskOption);
        rootCommand.AddOption(warmupOption);
        rootCommand.AddOption(workersOption);
        rootCommand.AddOption(concurrencyOption);
        rootCommand.AddOption(clientSharingOption);
        rootCommand.AddOption(protocolOption);
        rootCommand.AddOption(scenarioIdOption);
        rootCommand.AddOption(pipelineOption);
        rootCommand.AddOption(exampleOption);
        rootCommand.AddOption(outputOption);
        rootCommand.AddOption(compressionOption);
        rootCommand.AddOption(csvOutputOption);

        rootCommand.SetHandler(async (context) =>
        {
            var server = context.ParseResult.GetValueForArgument(serverArgument);
            var duration = context.ParseResult.GetValueForOption(durationOption);
            var requestsPerTask = context.ParseResult.GetValueForOption(requestsPerTaskOption);
            var warmup = context.ParseResult.GetValueForOption(warmupOption);
            var workers = context.ParseResult.GetValueForOption(workersOption);
            var concurrency = context.ParseResult.GetValueForOption(concurrencyOption);
            var clientSharing = context.ParseResult.GetValueForOption(clientSharingOption);
            var protocol = context.ParseResult.GetValueForOption(protocolOption);
            var scenarioId = context.ParseResult.GetValueForOption(scenarioIdOption);
            var pipeline = context.ParseResult.GetValueForOption(pipelineOption);
            var exampleType = context.ParseResult.GetValueForOption(exampleOption);
            var outputFormat = context.ParseResult.GetValueForOption(outputOption);
            var compression = context.ParseResult.GetValueForOption(compressionOption);
            var csvOutputPath = context.ParseResult.GetValueForOption(csvOutputOption);

            // Validate mutually exclusive options before starting or relaunching a workload.
            if (duration.HasValue && requestsPerTask.HasValue)
            {
                Console.Error.WriteLine("Error: --duration and --requests-per-task are mutually exclusive");
                context.ExitCode = 1;
                return;
            }

            if (!duration.HasValue && !requestsPerTask.HasValue)
            {
                duration = 10; // Default to 10 seconds if neither is specified
            }

            if (duration is <= 0)
            {
                Console.Error.WriteLine("Error: --duration must be greater than zero");
                context.ExitCode = 1;
                return;
            }

            if (requestsPerTask is <= 0)
            {
                Console.Error.WriteLine("Error: --requests-per-task must be greater than zero");
                context.ExitCode = 1;
                return;
            }

            if (OperatingSystem.IsWindows()
                && string.IsNullOrEmpty(Environment.GetEnvironmentVariable("DOTNET_EXTERNAL_AFFINITY")))
            {
                // On Windows, we self-limit our processor affinity by relaunching the process
                // with the processor affinity set to the worker count. This is cumbersome but
                // .NET has no easy way to limit max worker threads (you can mostly just INCREASE
                // it but not decrease it). We use affinity instead of processor time because if we
                // limit processor time, it still uses all the processors but becomes heavily
                // throttled by the operating system, which creates an unfair configuration.
                //
                // When DOTNET_EXTERNAL_AFFINITY is set, a launcher has already placed us
                // in a Job Object with an explicit processor set, so we skip the self-limiting and
                // let that external pinning govern.

                // Check if the current process is already in a job with the correct configuration.
                // We need to relaunch if:
                // 1. The process is not in a job at all, OR
                // 2. The process is in a job but it doesn't have the expected affinity
                //
                // We always relaunch rather than attempting to modify the job at runtime
                // because .NET caches some of this data, so it might not detect the changes
                // if we reconfigure/reassign job objects at runtime.
                bool needsRelaunch = false;

                try
                {
                    bool inJob = WindowsJobObject.IsCurrentProcessInJob();

                    if (!inJob)
                    {
                        // Not in any job - need to relaunch with our job configuration
                        needsRelaunch = true;
                    }
                    else
                    {
                        // In a job - check if it has the expected configuration
                        bool jobConfigured = WindowsJobObject.DoesCurrentJobHaveExpectedAffinity(workers);
                        if (!jobConfigured)
                        {
                            // In a job but with wrong configuration - need to relaunch
                            needsRelaunch = true;
                        }
                    }
                }
                catch (InvalidOperationException ex)
                {
                    Console.Error.WriteLine("Error: Unable to query current Job Object state.");
                    Console.Error.WriteLine($"Details: {ex.Message}");
                    context.ExitCode = 1;
                    return;
                }

                if (needsRelaunch)
                {
                    try
                    {
                        var exitCode = WindowsJobObject.RelaunchSelfWithJobObject(workers);
                        context.ExitCode = exitCode;
                    }
                    catch (InvalidOperationException ex)
                    {
                        Console.Error.WriteLine($"Error: Failed to relaunch with Job Object processor affinity limiting for {workers} workers");
                        Console.Error.WriteLine($"Details: {ex.Message}");
                        context.ExitCode = 1;
                    }

                    return;
                }
            }

            // Validate pipeline option
            if (pipeline != "minimal")
            {
                Console.Error.WriteLine("Error: Only 'minimal' pipeline mode is supported");
                context.ExitCode = 1;
                return;
            }

            // Parse protocol
            var httpVersion = protocol!.ToLowerInvariant() switch
            {
                "http1" => HttpVersion.Version11,
                "http2" => HttpVersion.Version20,
                "http3" => HttpVersion.Version30,
                _ => throw new ArgumentException($"Unsupported protocol: {protocol}. Use 'http1', 'http2', or 'http3'")
            };

            var protocolDisplay = FormatProtocol(httpVersion);

            var url = new Uri(server!);
            if (httpVersion == HttpVersion.Version30 && url.Scheme != Uri.UriSchemeHttps)
            {
                Console.Error.WriteLine("Error: HTTP/3 requires an HTTPS server");
                context.ExitCode = 1;
                return;
            }
            if (httpVersion == HttpVersion.Version30 && compression != ResponseCompression.None)
            {
                Console.Error.WriteLine("Error: the load-testing HTTP/3 configuration supports only --compression none");
                context.ExitCode = 1;
                return;
            }
            if (httpVersion == HttpVersion.Version30 && !QuicConnection.IsSupported)
            {
                Console.Error.WriteLine("Error: HTTP/3 is unavailable because this host does not provide a supported QUIC implementation");
                context.ExitCode = 1;
                return;
            }

            var durationTimeSpan = duration.HasValue ? TimeSpan.FromSeconds(duration.Value) : TimeSpan.Zero;

            IExample example = exampleType switch
            {
                Example.HelloWorld => new HelloWorldExample(),
                Example.RequestResponse => new RequestResponseExample(),
                Example.RequestResponseStreaming => new RequestResponseStreamingExample(),
                Example.Json => new JsonExample(),
                _ => new HelloWorldExample()
            };

            var exampleDisplay = FormatExample(exampleType);

            var options = new ScenarioOptions
            {
                Duration = durationTimeSpan,
                RequestsPerTask = requestsPerTask,
                Server = url,
                Warmup = TimeSpan.FromSeconds(warmup),
                Workers = workers,
                ConcurrencyPerWorker = concurrency,
                Protocol = httpVersion,
                ClientSharing = clientSharing,
                Compression = compression
            };

            var result = await LoadTester.RunScenario(example, options);

            // Calculate metrics
            var actualDuration = result.ActualDuration.TotalSeconds > 0 ? result.ActualDuration : durationTimeSpan;
            double throughput = result.Throughput(actualDuration);
            double successRate = result.SuccessRate() * 100.0;
            long requestUs = (long)Math.Round(result.MicrosecondsPerRequest(), MidpointRounding.AwayFromZero);
            double requestCycles = result.CyclesPerRequest();
            double requestBytes = result.BytesPerRequest();
            double processorUsagePct = result.ProcessorUsagePercent(workers);
            var clientSharingDisplay = FormatClientSharing(clientSharing);

            var compressionDisplay = FormatCompression(compression);
            var latencyP50Ms = FormatLatencyMilliseconds(result.LatencyP50Microseconds);
            var latencyP90Ms = FormatLatencyMilliseconds(result.LatencyP90Microseconds);
            var latencyP95Ms = FormatLatencyMilliseconds(result.LatencyP95Microseconds);
            var latencyP99Ms = FormatLatencyMilliseconds(result.LatencyP99Microseconds);
            var latencyP999Ms = FormatLatencyMilliseconds(result.LatencyP999Microseconds);
            var latencyMaxMs = FormatLatencyMilliseconds(result.LatencyMaxMicroseconds);
            var csvLine = FormatCsvLine(
                DateTime.UtcNow,
                options,
                result,
                exampleType,
                pipeline,
                actualDuration);

            switch (outputFormat)
            {
                case OutputFormat.Text:
                    Console.WriteLine($"Client:              dotnet");
                    Console.WriteLine($"Completion rate:     {throughput:F0} requests/sec");
                    Console.WriteLine($"Workers:             {workers}");
                    Console.WriteLine($"Concurrency:         {concurrency}");
                    Console.WriteLine($"Success Rate:        {successRate:F2}%");
                    if (duration.HasValue)
                    {
                        Console.WriteLine($"Schedule window:     {durationTimeSpan.TotalSeconds:F3} seconds");
                    }
                    Console.WriteLine($"Completion time:     {actualDuration.TotalSeconds:F3} seconds");
                    Console.WriteLine($"Example:             {exampleDisplay}");
                    Console.WriteLine($"Client Sharing:      {clientSharingDisplay}");
                    Console.WriteLine($"Protocol:            {protocolDisplay}");
                    Console.WriteLine($"Pipeline:            {pipeline}");
                    Console.WriteLine($"CPU us/req:          {requestUs}");
                    Console.WriteLine($"Latency p50:         {latencyP50Ms} ms");
                    Console.WriteLine($"Latency p90:         {latencyP90Ms} ms");
                    Console.WriteLine($"Latency p95:         {latencyP95Ms} ms");
                    Console.WriteLine($"Latency p99:         {latencyP99Ms} ms");
                    Console.WriteLine($"Latency p99.9:       {latencyP999Ms} ms");
                    Console.WriteLine($"Latency max:         {latencyMaxMs} ms");
                    Console.WriteLine($"Cycles/req:          {requestCycles:F0}");
                    Console.WriteLine($"Bytes/req:           {requestBytes:F0}");
                    Console.WriteLine($"Processor Usage:     {processorUsagePct:F2}%");
                    Console.WriteLine($"Compression:         {compressionDisplay}");
                    break;

                case OutputFormat.Csv:
                    Console.WriteLine(csvLine);
                    break;
            }

            if (!string.IsNullOrEmpty(csvOutputPath))
            {
                WriteCsvToFile(csvOutputPath, csvLine);
            }
        });

        return await rootCommand.InvokeAsync(args);
    }

    private static string FormatClientSharing(ClientSharing sharing)
    {
        return sharing switch
        {
            ClientSharing.Shared => "shared",
            ClientSharing.PerWorker => "per-worker",
            _ => sharing.ToString().ToLowerInvariant()
        };
    }

    private static string FormatProtocol(Version version)
    {
        if (version == HttpVersion.Version11)
        {
            return "HTTP/1.1";
        }

        if (version == HttpVersion.Version20)
        {
            return "HTTP/2";
        }

        if (version == HttpVersion.Version30)
        {
            return "HTTP/3";
        }

        return version.ToString();
    }

    private static string FormatExample(Example example)
    {
        return example switch
        {
            Example.HelloWorld => "hello-world",
            Example.RequestResponse => "request-response",
            Example.RequestResponseStreaming => "request-response-streaming",
            Example.Json => "json",
            _ => example.ToString()
        };
    }

    private static string FormatCompression(ResponseCompression compression)
    {
        return compression switch
        {
            ResponseCompression.None => "none",
            ResponseCompression.Gzip => "gzip",
            ResponseCompression.Deflate => "deflate",
            _ => compression.ToString().ToLowerInvariant()
        };
    }

    private static string FormatLatencyMilliseconds(ulong? latencyMicroseconds)
    {
        return latencyMicroseconds is { } value
            ? (value / 1000.0).ToString("F3", CultureInfo.InvariantCulture)
            : "n/a";
    }

    internal static string FormatCsvLine(
        DateTime timestamp,
        ScenarioOptions options,
        Statistics result,
        Example example,
        string pipeline,
        TimeSpan actualDuration)
    {
        var scheduleDuration = options.RequestsPerTask is null
            ? options.Duration.TotalSeconds.ToString("F3", CultureInfo.InvariantCulture)
            : "n/a";
        var unsupportedServerFields = string.Join(
            ',',
            Enumerable.Repeat("n/a", ServerColumnCount));

        return FormattableString.Invariant(
            $"{timestamp:yyyy-MM-ddTHH:mm:ss.fffZ},dotnet,gc,{result.Throughput(actualDuration):F0},{options.Workers},{options.ConcurrencyPerWorker},n/a,{scheduleDuration},{actualDuration.TotalSeconds:F3},{result.SuccessRate() * 100.0:F2},{FormatExample(example)},{FormatClientSharing(options.ClientSharing)},{FormatProtocol(options.Protocol)},{pipeline},{Math.Round(result.MicrosecondsPerRequest(), MidpointRounding.AwayFromZero)},{result.BytesPerRequest():F0},0,{result.ProcessorUsagePercent(options.Workers):F1},{result.CyclesPerRequest():F0},n/a,{FormatCompression(options.Compression)},{FormatLatencyMilliseconds(result.LatencyP50Microseconds)},{FormatLatencyMilliseconds(result.LatencyP90Microseconds)},{FormatLatencyMilliseconds(result.LatencyP95Microseconds)},{FormatLatencyMilliseconds(result.LatencyP99Microseconds)},{FormatLatencyMilliseconds(result.LatencyP999Microseconds)},{FormatLatencyMilliseconds(result.LatencyMaxMicroseconds)},{result.LatencySamples},{unsupportedServerFields}");
    }

    // Matches the server fields appended to the shared CSV schema.
    private const int ServerColumnCount = 17;
    internal const string CsvHeader = "time,client,allocator,completion_throughput,workers,concurrency,offered_rate,schedule_duration_secs,completion_duration_secs,success_rate,example,client_sharing,protocol,pipeline,us_per_req,bytes_per_req,allocs_per_req,processor_usage_pct,cycles_per_req,io_model,compression,lat_p50_ms,lat_p90_ms,lat_p95_ms,lat_p99_ms,lat_p999_ms,lat_max_ms,lat_samples,server_configuration,srv_requests,srv_duration_secs,srv_processors,srv_completion_processors_used,srv_busiest_completion_processor_pct,srv_us_per_req,srv_cycles_per_req,srv_processor_usage_pct,srv_processor_time_secs,srv_reads_per_req,srv_bytes_per_read,srv_writes_per_req,srv_bytes_per_write,srv_end_working_set_bytes,srv_peak_working_set_bytes,srv_end_private_bytes";

    private static void WriteCsvToFile(string path, string csvLine)
    {
        var fileInfo = new FileInfo(path);
        fileInfo.Directory?.Create();

        bool writeHeader = !fileInfo.Exists || fileInfo.Length == 0;

        using var writer = new StreamWriter(fileInfo.FullName, append: true);
        if (writeHeader)
        {
            writer.WriteLine(CsvHeader);
        }
        writer.WriteLine(csvLine);
    }
}

public enum ClientSharing
{
    Shared,
    PerWorker
}


public enum Example
{
    HelloWorld,
    RequestResponse,
    RequestResponseStreaming,
    Json
}

public enum OutputFormat
{
    Text,
    Csv
}

public enum ResponseCompression
{
    None,
    Gzip,
    Deflate
}

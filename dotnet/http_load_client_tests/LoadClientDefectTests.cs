// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Net;
using System.Text;
using System.Text.Json;
using HttpLoadModels;
using Xunit;

namespace HttpLoad.Tests;

public sealed class LoadClientDefectTests
{
    [Fact]
    public async Task JsonExampleRequiresAnAccessLogObject()
    {
        var validLog = SampleData.CreateSampleAccessLog();
        var validBody = JsonSerializer.Serialize(validLog, new JsonSerializerOptions
        {
            PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower
        });
        using var validClient = new HttpClient(new StaticResponseHandler(validBody));

        await new JsonExample().RunAsync(validClient, new Uri("http://localhost/json"));

        using var nullClient = new HttpClient(new StaticResponseHandler("null"));
        var error = await Assert.ThrowsAsync<JsonException>(
            () => new JsonExample().RunAsync(nullClient, new Uri("http://localhost/json")));

        Assert.Contains("access-log object", error.Message);
    }

    [Theory]
    [InlineData("--duration", "0")]
    [InlineData("--duration", "-1")]
    [InlineData("--requests-per-task", "0")]
    [InlineData("--requests-per-task", "-1")]
    public async Task MainRejectsNonpositiveMeasuredRunLimits(string option, string value)
    {
        var exitCode = await HttpLoad.Program.Main(
            ["http://localhost", "--warmup", "0", option, value]);

        Assert.Equal(1, exitCode);
    }

    [Fact]
    public async Task MeasurementCoordinatorPreservesDurationAndGateOrdering()
    {
        var expectedDuration = TimeSpan.FromSeconds(1);
        var snapshot = new LoadTester.MeasurementCoordinator.MeasurementSnapshot(10, 20, 30);
        var coordinator = new LoadTester.MeasurementCoordinator(
            expectedWorkers: 2,
            workerCount: 1,
            captureSnapshot: () => snapshot,
            durationProvider: () => expectedDuration);

        var firstStart = coordinator.WaitForMeasurementStartAsync().AsTask();
        Assert.False(firstStart.IsCompleted);
        await coordinator.WaitForMeasurementStartAsync();

        var firstCompletion = coordinator.WaitForMeasurementCompletionAsync().AsTask();
        Assert.False(firstCompletion.IsCompleted);
        await coordinator.WaitForMeasurementCompletionAsync();

        await firstStart.WaitAsync(TimeSpan.FromSeconds(10));
        await firstCompletion.WaitAsync(TimeSpan.FromSeconds(10));
        Assert.Equal(expectedDuration, coordinator.TotalDuration);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task MeasurementCoordinatorFaultsAllWaitersWhenSnapshotFails(bool failAtStart)
    {
        var failure = new InvalidOperationException("Injected snapshot failure.");
        var snapshotCount = 0;
        var snapshot = new LoadTester.MeasurementCoordinator.MeasurementSnapshot(10, 20, 30);
        var coordinator = new LoadTester.MeasurementCoordinator(
            expectedWorkers: 2,
            workerCount: 1,
            captureSnapshot: () =>
            {
                snapshotCount++;
                if ((failAtStart && snapshotCount == 1) || (!failAtStart && snapshotCount == 2))
                {
                    throw failure;
                }

                return snapshot;
            });

        var firstStart = coordinator.WaitForMeasurementStartAsync().AsTask();
        var secondStart = coordinator.WaitForMeasurementStartAsync().AsTask();
        if (failAtStart)
        {
            await AssertFaultsWith(firstStart, failure);
            await AssertFaultsWith(secondStart, failure);
            return;
        }

        await firstStart;
        await secondStart;
        var firstCompletion = coordinator.WaitForMeasurementCompletionAsync().AsTask();
        var secondCompletion = coordinator.WaitForMeasurementCompletionAsync().AsTask();
        await AssertFaultsWith(firstCompletion, failure);
        await AssertFaultsWith(secondCompletion, failure);
    }

    private static async Task AssertFaultsWith(Task task, InvalidOperationException expected)
    {
        var actual = await Assert.ThrowsAsync<InvalidOperationException>(
            () => task.WaitAsync(TimeSpan.FromSeconds(10)));
        Assert.Same(expected, actual);
    }

    private sealed class StaticResponseHandler(string responseBody) : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(
            HttpRequestMessage request,
            CancellationToken cancellationToken)
        {
            return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = new StringContent(responseBody, Encoding.UTF8, "application/json")
            });
        }
    }
}

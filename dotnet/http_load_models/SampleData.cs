// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

namespace HttpLoadModels;

public static class SampleData
{
    private const string LargeText = """
        Lorem ipsum dolor sit amet, consectetur adipiscing elit. Etiam suscipit nulla vitae urna malesuada, quis commodo quam sollicitudin.
        Pellentesque ultrices odio vitae mauris tempor imperdiet. Nulla id semper sapien. Donec euismod mi nec dapibus bibendum. Morbi euismod mauris eu lacus fringilla consequat.
        In sit amet efficitur dolor. Donec diam arcu, vehicula eget venenatis ac, egestas et lectus. Nunc dapibus nisl justo, vitae placerat nibh interdum a. Nulla tincidunt, leo
        vitae rhoncus luctus, elit nisi feugiat ipsum, nec molestie urna ipsum at eros. Maecenas tempor, augue eu semper venenatis, risus leo tristique sem, et semper lacus lacus id sem.
        Donec ultricies velit eu arcu consectetur, at luctus mauris rhoncus. Maecenas felis tortor, rutrum eu odio vitae, lacinia elementum enim. Vivamus fringilla justo tortor, at
        commodo turpis ullamcorper vel. Morbi quis egestas lacus.  Donec tincidunt faucibus ipsum, eu aliquet tellus pulvinar eu. Duis ut pulvinar dolor. Proin fermentum maximus tincidunt.
        Phasellus lacinia, velit at semper efficitur, velit tellus tincidunt quam, id sollicitudin elit neque id arcu. Quisque efficitur leo eget justo egestas porttitor. Nulla placerat,
        nisl a pellentesque blandit, ex tortor blandit nunc, id pulvinar ligula mi non lorem. Aenean et massa ornare velit porttitor rutrum. Etiam in mi luctus, accumsan quam vel, vulputate
        sem. Nunc elementum hendrerit odio vitae commodo. Proin blandit eros quis ipsum lobortis bibendum. In luctus ac sem ut elementum. Quisque gravida a eros eget viverra. Nullam in
        interdum leo. Ut sed elementum libero. Aliquam in vestibulum tortor. Integer viverra nisi vitae rutrum eleifend. Sed dapibus arcu enim, non vestibulum lacus posuere at. Duis quis
        maximus mi. Proin vitae tincidunt mauris. Sed ut velit bibendum, malesuada elit eget, viverra enim. Phasellus nec risus nec arcu porttitor dignissim. Quisque dapibus non justo rutrum congue.
        Maecenas rutrum felis sit amet lacinia viverra. Phasellus venenatis volutpat est, vitae dictum arcu lacinia maximus. Ut risus urna, maximus eget felis sit amet, maximus pharetra leo.
        Phasellus viverra eget mi non lacinia. Donec mi mauris, suscipit vel eros ut, dictum sodales sapien. Nam pharetra eros sed purus tincidunt, id aliquet urna imperdiet. Donec lorem ex,
        interdum quis tellus quis, suscipit facilisis mauris. Mauris quis sapien a dui finibus fermentum vestibulum accumsan eros. Morbi maximus lorem pretium mauris aliquet, sed molestie neque blandit.
        Nunc viverra orci vel tristique maximus. Sed semper, lacus vel rutrum blandit, mi nunc vehicula arcu, at vestibulum ante ligula elementum enim. Maecenas pellentesque nulla vitae dignissim elementum.
        Suspendisse lacus leo, convallis eget dui eu, lacinia faucibus leo. Suspendisse quis libero id ligula maximus elementum. Duis vel pretium libero. Aliquam iaculis, augue nec porttitor pellentesque,
        quam ligula ultricies mauris, a dapibus mauris dolor vitae leo. Mauris et mauris non nisi auctor lacinia. Nunc sed lacinia volutpat.
        """;

    public static AccessLog CreateSampleAccessLog()
    {
        return new AccessLog
        {
            Id = "log_20250905_000001",
            Ts = "2025-09-05T13:55:27.123Z",
            Status = 200,
            DurationMs = 183,
            SrcIp = "203.0.113.42",
            Method = "GET",
            Path = "/api/v1/orders/ORD-741258",
            Query = "expand=items,totals&lang=en-US",
            Referer = "https://example.com/app/orders",
            UserAgent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/139.0.0.0 Safari/537.36",

            Client = new Client
            {
                CustomerId = "CUST-001234",
                SessionId = "SESS-5f6e2f2c-2b94-4d1d-9a0e-3b1d9f8f1d11",
                Device = "Desktop",
                Os = "Windows 10",
                AppVersion = "web-2025.09.05+build.139",
                Locale = "en-US"
            },

            Geo = new Geo
            {
                Country = "US",
                Region = "CA",
                City = "San Francisco",
                Timezone = "America/Los_Angeles",
                Coords = [37.7749, -122.4194]
            },

            Http = new Http
            {
                Scheme = "https",
                Protocol = "HTTP/2",
                RequestId = "req_9b1deb4d-b5a2-4e90-9f12-6b1c1f9a0001",
                ContentType = "application/json",
                Accept = "application/json",
                CacheControl = "no-cache, max-age=0",
                Etag = "W/\"1a2b3c4d5e\""
            },

            Tags =
            [
                "auth",
                "orders",
                "read",
                "cache:miss",
                "blue/green",
                "edge:iad",
                "tier:web",
                "pci:none",
                "region:us-west",
                "feature:recommendations",
                "ab:bucketA",
                "experiment:home",
                "device:desktop",
                "bot:0",
                "risk:low",
                "tenant:default",
                "trace:sampled",
                "rate:std",
                "proto:h2",
                "gzip:on",
                "cdn:ok",
                "app:storefront",
                "svc:orders",
                "route:orders.by-id"
            ],

            Cookies =
            [
                "sid=SESS-5f6e2f2c; Path=/; Secure; HttpOnly",
                "uid=CUST-001234; Max-Age=31536000; SameSite=Lax",
                "expA=home-v3; Max-Age=86400",
                "last=ORD-741258; Max-Age=604800",
                "prefs=lang%3Den-US%26tz%3DPST",
                "cart=empty",
                "ab=bucketA",
                "clid=web",
                "rid=req_9b1deb4d",
                "theme=light",
                "persist=true",
                "consent=necessary",
                "metrics=on",
                "beta=off",
                "expB=none",
                "flags=a,b,c",
                "v=139",
                "seg=p1",
                "edge=iad",
                "t=169392",
                "sso=na",
                "origin=sf",
                "promo=none",
                "opt=0"
            ],

            PayloadLarge = LargeText,
            NotesLarge = LargeText
        };
    }
}

// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared serde data models for HTTP load testing.

#![allow(
    missing_docs,
    reason = "This unpublished fixture crate exposes data fields only to in-repository load-test programs"
)]

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct AccessLog<'a> {
    #[serde(borrow)]
    pub id: Cow<'a, str>,
    #[serde(borrow)]
    pub ts: Cow<'a, str>, // ISO-8601
    pub status: u16,
    pub duration_ms: u32,
    #[serde(borrow)]
    pub src_ip: Cow<'a, str>,
    #[serde(borrow)]
    pub method: Cow<'a, str>,
    #[serde(borrow)]
    pub path: Cow<'a, str>,
    #[serde(borrow)]
    pub query: Cow<'a, str>,
    #[serde(borrow)]
    pub referer: Cow<'a, str>,
    #[serde(borrow)]
    pub user_agent: Cow<'a, str>,

    #[serde(borrow)]
    pub client: Client<'a>,

    #[serde(borrow)]
    pub geo: Geo<'a>,

    #[serde(borrow)]
    pub http: Http<'a>,

    // Fixed-size arrays (no Vec) to avoid heap churn and still add size.
    #[serde(borrow)]
    pub tags: [Cow<'a, str>; 24],
    #[serde(borrow)]
    pub cookies: [Cow<'a, str>; 24],

    // Big fields to reach ~10KB. In the sample we allocate these two only.
    #[serde(borrow)]
    pub payload_large: Cow<'a, str>,
    #[serde(borrow)]
    pub notes_large: Cow<'a, str>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Client<'a> {
    #[serde(borrow)]
    pub customer_id: Cow<'a, str>,
    #[serde(borrow)]
    pub session_id: Cow<'a, str>,
    #[serde(borrow)]
    pub device: Cow<'a, str>,
    #[serde(borrow)]
    pub os: Cow<'a, str>,
    #[serde(borrow)]
    pub app_version: Cow<'a, str>,
    #[serde(borrow)]
    pub locale: Cow<'a, str>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Geo<'a> {
    #[serde(borrow)]
    pub country: Cow<'a, str>,
    #[serde(borrow)]
    pub region: Cow<'a, str>,
    #[serde(borrow)]
    pub city: Cow<'a, str>,
    #[serde(borrow)]
    pub timezone: Cow<'a, str>,
    pub coords: [f64; 2], // lat, lon
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Http<'a> {
    #[serde(borrow)]
    pub scheme: Cow<'a, str>, // "http" | "https"
    #[serde(borrow)]
    pub protocol: Cow<'a, str>, // "HTTP/1.1" | "HTTP/2"
    #[serde(borrow)]
    pub request_id: Cow<'a, str>,
    #[serde(borrow)]
    pub content_type: Cow<'a, str>,
    #[serde(borrow)]
    pub accept: Cow<'a, str>,
    #[serde(borrow)]
    pub cache_control: Cow<'a, str>,
    #[serde(borrow)]
    pub etag: Cow<'a, str>,
}

// --- Sample builder for load tests -------------------------------------------------------------

fn b(s: &'static str) -> Cow<'static, str> {
    Cow::Borrowed(s)
}

const TEXT: &str = include_str!("large_text.txt");

#[must_use]
pub fn sample_access_log() -> AccessLog<'static> {
    let payload_large = Cow::Borrowed(TEXT);
    let notes_large = Cow::Borrowed(TEXT);

    AccessLog {
        id: b("log_20250905_000001"),
        ts: b("2025-09-05T13:55:27.123Z"),
        status: 200,
        duration_ms: 183,
        src_ip: b("203.0.113.42"),
        method: b("GET"),
        path: b("/api/v1/orders/ORD-741258"),
        query: b("expand=items,totals&lang=en-US"),
        referer: b("https://example.com/app/orders"),
        user_agent: b(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/139.0.0.0 Safari/537.36",
        ),

        client: Client {
            customer_id: b("CUST-001234"),
            session_id: b("SESS-5f6e2f2c-2b94-4d1d-9a0e-3b1d9f8f1d11"),
            device: b("Desktop"),
            os: b("Windows 10"),
            app_version: b("web-2025.09.05+build.139"),
            locale: b("en-US"),
        },

        geo: Geo {
            country: b("US"),
            region: b("CA"),
            city: b("San Francisco"),
            timezone: b("America/Los_Angeles"),
            coords: [37.7749, -122.4194],
        },

        http: Http {
            scheme: b("https"),
            protocol: b("HTTP/2"),
            request_id: b("req_9b1deb4d-b5a2-4e90-9f12-6b1c1f9a0001"),
            content_type: b("application/json"),
            accept: b("application/json"),
            cache_control: b("no-cache, max-age=0"),
            etag: b("W/1a2b3c4d5e"),
        },

        tags: [
            b("auth"),
            b("orders"),
            b("read"),
            b("cache:miss"),
            b("blue/green"),
            b("edge:iad"),
            b("tier:web"),
            b("pci:none"),
            b("region:us-west"),
            b("feature:recommendations"),
            b("ab:bucketA"),
            b("experiment:home"),
            b("device:desktop"),
            b("bot:0"),
            b("risk:low"),
            b("tenant:default"),
            b("trace:sampled"),
            b("rate:std"),
            b("proto:h2"),
            b("gzip:on"),
            b("cdn:ok"),
            b("app:storefront"),
            b("svc:orders"),
            b("route:orders.by-id"),
        ],

        cookies: [
            b("sid=SESS-5f6e2f2c; Path=/; Secure; HttpOnly"),
            b("uid=CUST-001234; Max-Age=31536000; SameSite=Lax"),
            b("expA=home-v3; Max-Age=86400"),
            b("last=ORD-741258; Max-Age=604800"),
            b("prefs=lang%3Den-US%26tz%3DPST"),
            b("cart=empty"),
            b("ab=bucketA"),
            b("clid=web"),
            b("rid=req_9b1deb4d"),
            b("theme=light"),
            b("persist=true"),
            b("consent=necessary"),
            b("metrics=on"),
            b("beta=off"),
            b("expB=none"),
            b("flags=a,b,c"),
            b("v=139"),
            b("seg=p1"),
            b("edge=iad"),
            b("t=169392"),
            b("sso=na"),
            b("origin=sf"),
            b("promo=none"),
            b("opt=0"),
        ],

        payload_large,
        notes_large,
    }
}

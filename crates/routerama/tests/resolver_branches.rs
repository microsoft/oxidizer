// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Static, dynamic, and mixed generated resolver branches.

use routerama::{HttpMethod, ResolveError, resolver};

#[resolver]
#[derive(Debug, PartialEq)]
enum StaticOnly {
    #[route(GET, "/ready")]
    Ready,
}

#[resolver]
#[derive(Debug, PartialEq)]
enum EmptyRoutes {}

#[resolver]
#[derive(Debug, PartialEq)]
enum P {
    #[route(GET, "/items/{id}")]
    Item { id: u32 },
}

#[resolver]
#[derive(Debug, PartialEq)]
enum DynamicOnly {
    Unit,
    Number { r#type: u32 },
}

#[resolver]
#[derive(Debug, PartialEq)]
enum MixedRoutes<'p> {
    #[route(GET, "/verb/{value}:lookup")]
    Verb {
        value: &'p str,
    },
    #[route(GET, "/plain/{value}")]
    Plain {
        value: &'p str,
    },
    #[route(GET, "/health")]
    Health,
    Dynamic {
        value: String,
    },
}

#[test]
fn generated_static_only_resolver_has_no_synthetic_lifetime() {
    let resolver = StaticOnly::resolver();
    assert_eq!(resolver.resolve("GET", "/ready"), Ok(StaticOnly::Ready));
    assert_eq!(resolver.resolve("POST", "/ready"), Err(ResolveError::NotFound("/ready")));
    assert_eq!(resolver.resolve("GET", "/absent"), Err(ResolveError::NotFound("/absent")));
    assert_eq!(
        EmptyRoutes::resolver().resolve("GET", "/books"),
        Err(ResolveError::NotFound("/books"))
    );
    assert_eq!(
        EmptyRoutes::resolver().resolve("GET", "/books?q=x"),
        Err(ResolveError::InvalidPath("/books?q=x"))
    );
    assert_eq!(
        EmptyRoutes::resolver().resolve("GET", "/books#top"),
        Err(ResolveError::InvalidPath("/books#top"))
    );
}

#[test]
fn enum_named_p_resolves_through_inherent_and_trait_methods() {
    let resolver = P::resolver();
    assert_eq!(resolver.resolve("GET", "/items/7"), Ok(P::Item { id: 7 }));
    assert_eq!(
        <_ as routerama::Resolver>::resolve(&resolver, "GET", "/items/7"),
        Ok(P::Item { id: 7 })
    );
}

#[test]
fn wide_overlapping_affixes_select_most_specific_match_and_fall_back_on_method() {
    #[resolver]
    #[derive(Debug, PartialEq)]
    enum WideAffix {
        P1 { rest: String },
        P2 { rest: String },
        P3 { rest: String },
        P4 { rest: String },
        P5 { rest: String },
        P6 { rest: String },
        PostP2 { rest: String },
    }

    let resolver = WideAffix::builder()
        .add_p1(HttpMethod::GET, "/a{rest}")
        .add_p2(HttpMethod::GET, "/aa{rest}")
        .add_p3(HttpMethod::GET, "/aaa{rest}")
        .add_p4(HttpMethod::GET, "/aaaa{rest}")
        .add_p5(HttpMethod::GET, "/aaaaa{rest}")
        .add_p6(HttpMethod::GET, "/aaaaaa{rest}")
        .add_post_p2(HttpMethod::POST, "/aa{rest}")
        .build()
        .unwrap();

    assert_eq!(resolver.resolve("GET", "/aaaaaaz"), Ok(WideAffix::P6 { rest: String::from("z") }));
    assert_eq!(
        resolver.resolve("POST", "/aaaaaaz"),
        Ok(WideAffix::PostP2 {
            rest: String::from("aaaaz")
        })
    );
    assert_eq!(resolver.resolve("DELETE", "/aaaaaaz"), Err(ResolveError::NotFound("/aaaaaaz")));
}

#[test]
fn generated_dynamic_only_resolver_preserves_raw_field_error_keys() {
    let resolver = DynamicOnly::builder()
        .add_unit(HttpMethod::GET, "/unit")
        .add_number(HttpMethod::GET, "/number/{type}")
        .build()
        .expect("every dynamic variant has a valid registration");
    assert_eq!(resolver.resolve("GET", "/unit"), Ok(DynamicOnly::Unit));
    assert_eq!(resolver.resolve("GET", "/number/41"), Ok(DynamicOnly::Number { r#type: 41 }));
    assert_eq!(resolver.resolve("GET", "/number/bad"), Err(ResolveError::InvalidCapture("type")));
    assert_eq!(resolver.resolve("GET", "/missing"), Err(ResolveError::NotFound("/missing")));
}

#[test]
fn generated_mixed_resolver_retains_earlier_verbs_and_borrowed_static_values() {
    let resolver = MixedRoutes::builder()
        .add_dynamic(HttpMethod::GET, "/dynamic/{value}")
        .build()
        .expect("the dynamic registration complements the two static variants");
    let path = String::from("/verb/value:lookup");
    let matched = resolver.resolve("GET", &path).expect("the first static route retains its verb");
    let MixedRoutes::Verb { value } = matched else {
        panic!("the verb route must select its own static variant");
    };
    assert_eq!(value, "value");
    assert_eq!(value.as_ptr(), path.as_ptr().wrapping_add(6));
    assert_eq!(resolver.resolve("GET", "/plain/raw"), Ok(MixedRoutes::Plain { value: "raw" }));
    assert_eq!(resolver.resolve("GET", "/health"), Ok(MixedRoutes::Health));
    assert_eq!(
        resolver.resolve("GET", "/dynamic/a%20b"),
        Ok(MixedRoutes::Dynamic {
            value: String::from("a b")
        })
    );
    assert_eq!(
        resolver.resolve("GET", "/dynamic/a:unknown"),
        Err(ResolveError::NotFound("/dynamic/a:unknown"))
    );
    assert_eq!(
        resolver.resolve("GET", "/verb/value:wrong"),
        Err(ResolveError::NotFound("/verb/value:wrong"))
    );
}

#[test]
fn hybrid_single_scan_handles_deep_dynamic_routes_verbs_and_invalid_paths() {
    use routerama::RouteTable;

    #[resolver]
    #[derive(Debug, PartialEq)]
    enum DeepHybrid {
        #[route(GET, "/items/{id}")]
        StaticItem {
            id: u32,
        },
        DeepDynamic {
            tail: String,
        },
        VerbDynamic {
            id: String,
        },
    }

    let resolver = DeepHybrid::builder()
        .add_deep_dynamic(HttpMethod::GET, "/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/{tail}")
        .add_verb_dynamic(HttpMethod::POST, "/items/{id}:archive")
        .build()
        .unwrap();

    // Static hit and coercion error (must not fall back to dynamic).
    assert_eq!(resolver.resolve("GET", "/items/42"), Ok(DeepHybrid::StaticItem { id: 42 }));
    assert_eq!(
        resolver.resolve("GET", "/items/not-a-number"),
        Err(ResolveError::InvalidCapture("id"))
    );

    // 17-segment dynamic route exceeds the 16-slot inline scan buffer.
    let deep = "/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/final%20val";
    assert_eq!(
        resolver.resolve("GET", deep),
        Ok(DeepHybrid::DeepDynamic {
            tail: String::from("final val")
        })
    );
    let hit = resolver.match_route("GET", deep).unwrap();
    assert_eq!(hit.template().as_str(), "/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/{tail}");
    assert_eq!(hit.parameter("tail"), Some("final%20val"));

    // Dynamic `:verb` route must not be swallowed by static `/items/{id}`.
    assert_eq!(
        resolver.resolve("POST", "/items/99:archive"),
        Ok(DeepHybrid::VerbDynamic { id: String::from("99") })
    );
    assert_eq!(
        resolver.match_route("POST", "/items/99:archive").unwrap().template().as_str(),
        "/items/{id}:archive"
    );
    // Static route must not match a request with a trailing `:verb` when only dynamic routes split verbs.
    assert_eq!(
        resolver.resolve("GET", "/items/42:archive"),
        Err(ResolveError::NotFound("/items/42:archive"))
    );
    assert!(resolver.match_route("GET", "/items/42:archive").is_none());

    // Invalid paths with query or fragment delimiters are rejected before matching.
    assert_eq!(
        resolver.resolve("GET", "/items/42?q=1"),
        Err(ResolveError::InvalidPath("/items/42?q=1"))
    );
    assert_eq!(
        resolver.resolve("POST", "/items/99:archive#frag"),
        Err(ResolveError::InvalidPath("/items/99:archive#frag"))
    );
    assert!(resolver.match_route("GET", "/items/42?q=1").is_none());
    assert!(resolver.match_route("POST", "/items/99:archive#frag").is_none());
}

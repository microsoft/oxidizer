// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use std::str::FromStr;

use data_privacy::{RedactedDisplay, Redactor};
use http::uri::PathAndQuery as HttpPathAndQuery;
use ohno::Labeled;
use templated_uri::{BaseUri, PathAndQuery, PathAndQueryTemplate, Uri, UriError};

#[derive(Debug)]
struct FixedTemplate;

impl RedactedDisplay for FixedTemplate {
    fn fmt(&self, _redactor: &dyn Redactor, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("/fixed/template")
    }
}

impl PathAndQueryTemplate for FixedTemplate {
    fn render(&self) -> String {
        "/fixed/template".to_owned()
    }

    fn to_path_and_query(&self) -> Result<HttpPathAndQuery, UriError> {
        Ok(HttpPathAndQuery::from_static("/fixed/template"))
    }

    fn template(&self) -> &'static str {
        "/fixed/template"
    }

    fn format_template(&self) -> &'static str {
        "/fixed/template"
    }

    fn label(&self) -> Option<&'static str> {
        None
    }
}

#[test]
fn from_path_and_query_roundtrip() {
    let path = HttpPathAndQuery::from_str("/path/to/resource?query=param").unwrap();
    let target_path: PathAndQuery = path.clone().into();
    assert_eq!(target_path.template(), "/path/to/resource?query=param");
    assert_eq!(target_path.to_string().declassify_ref(), "/path/to/resource?query=param");
    assert_eq!(HttpPathAndQuery::try_from(&target_path).unwrap(), path);
    assert_eq!(
        Uri::from(target_path.clone()).to_string(),
        Uri::default().with_path_and_query(target_path).to_string()
    );
}

#[test]
fn try_from_uri_without_path_errors() {
    let uri = Uri::default().with_base(BaseUri::from_static("https://example.com/"));

    let result: Result<PathAndQuery, UriError> = uri.try_into();
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("does not have a path and query component"));
}

#[test]
fn try_from_uri_with_path_succeeds() {
    let path = HttpPathAndQuery::from_static("/test/path?query=value");
    let uri = Uri::default().with_path_and_query(path);

    let target_paq: PathAndQuery = uri.try_into().unwrap();
    assert_eq!(target_paq.to_string().declassify_ref(), "/test/path?query=value");
}

#[test]
fn try_from_owned_and_borrowed_paths_to_http_path_and_query() {
    let path = HttpPathAndQuery::from_static("/owned/path?query=value");
    let target_path: PathAndQuery = path.clone().into();

    let converted: HttpPathAndQuery = HttpPathAndQuery::try_from(target_path.clone()).unwrap();
    assert_eq!(converted, path);

    let converted_ref: HttpPathAndQuery = HttpPathAndQuery::try_from(&target_path).unwrap();
    assert_eq!(converted, converted_ref);
}

#[test]
fn try_from_str_succeeds() {
    let target_path = PathAndQuery::try_from("/api/v1/users?active=true").unwrap();
    assert_eq!(target_path.to_string().declassify_ref(), "/api/v1/users?active=true");
}

#[test]
fn try_from_str_invalid_errors() {
    let err = PathAndQuery::try_from("/invalid path\0").unwrap_err();
    assert_eq!(err.label(), "uri_invalid");
}

#[test]
fn try_from_str_without_leading_slash_errors() {
    let err = PathAndQuery::try_from("api/v1/users").unwrap_err();
    assert_eq!(err.label(), "uri_invalid");
}

#[test]
fn try_from_string_succeeds() {
    let target_path = PathAndQuery::try_from(String::from("/api/v1/users?active=true")).unwrap();
    assert_eq!(target_path.to_string().declassify_ref(), "/api/v1/users?active=true");
}

#[test]
fn try_from_string_invalid_errors() {
    let err = PathAndQuery::try_from(String::from("api/v1/users")).unwrap_err();
    assert_eq!(err.label(), "uri_invalid");
}

#[test]
fn is_templated_is_true_for_template() {
    assert!(PathAndQuery::from_template(FixedTemplate).is_templated());
}

#[test]
fn is_templated_is_false_for_plain_path() {
    assert!(!PathAndQuery::from_static("/api/v1/users").is_templated());
}

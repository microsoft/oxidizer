// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The values of one client request, and the events that end it.

use std::borrow::Cow;
use std::sync::Arc;

use http::uri::Authority;
use http::{Method, StatusCode, Version};
use http_extensions::HttpError;
use observed::{Sink, Text, emit};
use ohno::ErrorExt;

use super::events::{
    Dimensions, RequestAbandoned, RequestComplete, RequestCompleteWithErrorStatus, RequestError, RequestTotalAbandoned,
    RequestTotalComplete, RequestTotalCompleteWithErrorStatus, RequestTotalError,
};
use super::full_url::FullUrl;
use super::layer::Client;
use crate::body_buffer::BodyBuffer;
use crate::body_field::BodyField;
use crate::drop_guard::EmitEvents;
use crate::header_fields::{Headers, RequestAndResponseHeaders};
use crate::request_body::RequestBodyBuffer;
use crate::shared::{http_method_name, method_original, protocol_version};

pub(crate) enum RequestEnd<'a> {
    /// The handler returned a response with this status and version, and the buffer of its body if the layer logs it.
    Complete(StatusCode, Version, Option<&'a BodyBuffer>),
    /// The handler returned this error.
    Error(&'a HttpError),
    /// The handler panicked.
    Panic,
    /// The caller dropped the request future before the handler returned.
    Abandoned,
}

/// The values of one client request that its events record.
///
/// When the middleware logs a response body that streams, the drop guard of the request moves with these values into the
/// pending event that the body owns, so they own their data.
pub(crate) struct ClientRequest {
    pub(crate) sink: Sink,
    pub(crate) client: Arc<Client>,
    pub(crate) method: Method,
    pub(crate) scheme: Text,
    pub(crate) authority: Option<Authority>,
    pub(crate) server_port: Option<u16>,
    pub(crate) url_template: Option<Cow<'static, str>>,
    pub(crate) full_url: Option<FullUrl>,
    pub(crate) headers: Option<Box<RequestAndResponseHeaders>>,
    pub(crate) request_body_buffer: RequestBodyBuffer,
}

impl EmitEvents for ClientRequest {
    type RequestEnd<'a> = RequestEnd<'a>;

    const ABANDONED: RequestEnd<'static> = RequestEnd::Abandoned;

    #[expect(
        clippy::too_many_lines,
        reason = "a request can end in four ways, and the code for each way lists all fields of each event that it can emit"
    )]
    fn emit_events(&self, end: RequestEnd<'_>, duration_secs: f64) {
        let method = http_method_name(&self.method);
        let server_address = || {
            self.authority
                .as_ref()
                .map(|authority| Text::from(Arc::<str>::from(authority.host())))
        };
        let url_template = || match &self.url_template {
            Some(Cow::Borrowed(template)) => Text::from(*template),
            Some(Cow::Owned(template)) => Text::from(Arc::<str>::from(template.as_str())),
            None => Text::from("unknown"),
        };
        let full_url = self.full_url.as_ref();
        let dimensions = || Dimensions(&self.client.dimensions);
        let headers = self.headers.as_deref();
        let request_headers = || Headers(headers.and_then(|headers| headers.request.as_ref()));
        let response_headers = || Headers(headers.and_then(|headers| headers.response.as_ref()));
        let request_body = || BodyField::request(self.request_body_buffer.text(), self.client.request_body_data_class.as_ref());
        match end {
            RequestEnd::Complete(status_code, version, response_body_buffer) => {
                let response_body = || {
                    BodyField::response(
                        response_body_buffer.map(BodyBuffer::text),
                        self.client.response_body_data_class.as_ref(),
                    )
                };
                let has_error_status = status_code.is_client_error() || status_code.is_server_error();
                if self.client.report_total_duration {
                    if has_error_status {
                        emit!(
                            self.sink,
                            RequestTotalCompleteWithErrorStatus {
                                method,
                                method_original: method_original(&self.method),
                                scheme: self.scheme.clone(),
                                protocol_name: "http",
                                protocol_version: protocol_version(version),
                                server_address: server_address(),
                                server_port: self.server_port,
                                url_template: url_template(),
                                full_url,
                                status_code: status_code.as_u16(),
                                dimensions: dimensions(),
                                duration_secs,
                                request_headers: request_headers(),
                                response_headers: response_headers(),
                                request_body: request_body(),
                                response_body: response_body(),
                            }
                        );
                    } else {
                        emit!(
                            self.sink,
                            RequestTotalComplete {
                                method,
                                method_original: method_original(&self.method),
                                scheme: self.scheme.clone(),
                                protocol_name: "http",
                                protocol_version: protocol_version(version),
                                server_address: server_address(),
                                server_port: self.server_port,
                                url_template: url_template(),
                                full_url,
                                status_code: status_code.as_u16(),
                                dimensions: dimensions(),
                                duration_secs,
                                request_headers: request_headers(),
                                response_headers: response_headers(),
                                request_body: request_body(),
                                response_body: response_body(),
                            }
                        );
                    }
                } else if has_error_status {
                    emit!(
                        self.sink,
                        RequestCompleteWithErrorStatus {
                            method,
                            method_original: method_original(&self.method),
                            scheme: self.scheme.clone(),
                            protocol_name: "http",
                            protocol_version: protocol_version(version),
                            server_address: server_address(),
                            server_port: self.server_port,
                            url_template: url_template(),
                            full_url,
                            status_code: status_code.as_u16(),
                            dimensions: dimensions(),
                            duration_secs,
                            request_headers: request_headers(),
                            response_headers: response_headers(),
                            request_body: request_body(),
                            response_body: response_body(),
                        }
                    );
                } else {
                    emit!(
                        self.sink,
                        RequestComplete {
                            method,
                            method_original: method_original(&self.method),
                            scheme: self.scheme.clone(),
                            protocol_name: "http",
                            protocol_version: protocol_version(version),
                            server_address: server_address(),
                            server_port: self.server_port,
                            url_template: url_template(),
                            full_url,
                            status_code: status_code.as_u16(),
                            dimensions: dimensions(),
                            duration_secs,
                            request_headers: request_headers(),
                            response_headers: response_headers(),
                            request_body: request_body(),
                            response_body: response_body(),
                        }
                    );
                }
            }
            RequestEnd::Error(error) => {
                if self.client.report_total_duration {
                    emit!(
                        self.sink,
                        RequestTotalError {
                            method,
                            method_original: method_original(&self.method),
                            scheme: self.scheme.clone(),
                            server_address: server_address(),
                            server_port: self.server_port,
                            url_template: url_template(),
                            full_url,
                            error_type: Text::from((self.client.error_labels)(error).into_cow()),
                            exception_message: self.client.log_exception_messages.then(|| Text::from(error.message())),
                            dimensions: dimensions(),
                            duration_secs,
                            request_headers: request_headers(),
                            request_body: request_body(),
                        }
                    );
                } else {
                    emit!(
                        self.sink,
                        RequestError {
                            method,
                            method_original: method_original(&self.method),
                            scheme: self.scheme.clone(),
                            server_address: server_address(),
                            server_port: self.server_port,
                            url_template: url_template(),
                            full_url,
                            error_type: Text::from((self.client.error_labels)(error).into_cow()),
                            exception_message: self.client.log_exception_messages.then(|| Text::from(error.message())),
                            dimensions: dimensions(),
                            duration_secs,
                            request_headers: request_headers(),
                            request_body: request_body(),
                        }
                    );
                }
            }
            RequestEnd::Panic => {
                if self.client.report_total_duration {
                    emit!(
                        self.sink,
                        RequestTotalError {
                            method,
                            method_original: method_original(&self.method),
                            scheme: self.scheme.clone(),
                            server_address: server_address(),
                            server_port: self.server_port,
                            url_template: url_template(),
                            full_url,
                            error_type: Text::from("panic"),
                            exception_message: None,
                            dimensions: dimensions(),
                            duration_secs,
                            request_headers: request_headers(),
                            request_body: request_body(),
                        }
                    );
                } else {
                    emit!(
                        self.sink,
                        RequestError {
                            method,
                            method_original: method_original(&self.method),
                            scheme: self.scheme.clone(),
                            server_address: server_address(),
                            server_port: self.server_port,
                            url_template: url_template(),
                            full_url,
                            error_type: Text::from("panic"),
                            exception_message: None,
                            dimensions: dimensions(),
                            duration_secs,
                            request_headers: request_headers(),
                            request_body: request_body(),
                        }
                    );
                }
            }
            RequestEnd::Abandoned => {
                if self.client.report_total_duration {
                    emit!(
                        self.sink,
                        RequestTotalAbandoned {
                            method,
                            method_original: method_original(&self.method),
                            scheme: self.scheme.clone(),
                            server_address: server_address(),
                            server_port: self.server_port,
                            url_template: url_template(),
                            full_url,
                            error_type: "abandoned",
                            dimensions: dimensions(),
                            duration_secs,
                            request_headers: request_headers(),
                            request_body: request_body(),
                        }
                    );
                } else {
                    emit!(
                        self.sink,
                        RequestAbandoned {
                            method,
                            method_original: method_original(&self.method),
                            scheme: self.scheme.clone(),
                            server_address: server_address(),
                            server_port: self.server_port,
                            url_template: url_template(),
                            full_url,
                            error_type: "abandoned",
                            dimensions: dimensions(),
                            duration_secs,
                            request_headers: request_headers(),
                            request_body: request_body(),
                        }
                    );
                }
            }
        }
    }
}

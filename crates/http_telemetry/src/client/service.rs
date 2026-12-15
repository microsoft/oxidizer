// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The request path of the client middleware.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;

use futures::FutureExt;
use futures::future::Either;
use http_extensions::{HttpRequest, HttpResponse, RequestExt, RequestHandler, Result, UriTemplateLabel};
use observed::{Event, Text};

use super::events::{
    RequestAbandoned, RequestComplete, RequestCompleteWithErrorStatus, RequestError, RequestTotalAbandoned, RequestTotalComplete,
    RequestTotalCompleteWithErrorStatus, RequestTotalError,
};
use super::full_url::FullUrl;
use super::layer::Client;
use super::request::{ClientRequest, RequestEnd};
use super::response_body::emit_with_response_body;
use crate::Telemetry;
use crate::drop_guard::TelemetryDropGuard;
use crate::header_fields::RequestAndResponseHeaders;
use crate::request_body::RequestBodyBuffer;
use crate::shared::{OTHER, known_scheme};
use crate::telemetry::LayerOptions;

impl<T: RequestHandler> Telemetry<T> {
    /// The [`execute`](layered::Service::execute) of a client middleware.
    pub(crate) fn execute_client(
        &self,
        options: &LayerOptions<Client>,
        mut input: HttpRequest,
    ) -> impl Future<Output = Result<HttpResponse>> + Send {
        let client = options.load();
        // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "`is_interested` gives the same answer in each order of the descriptions.")]
        let descriptions = if client.report_total_duration {
            [
                RequestTotalComplete::DESCRIPTION,
                RequestTotalCompleteWithErrorStatus::DESCRIPTION,
                RequestTotalError::DESCRIPTION,
                RequestTotalAbandoned::DESCRIPTION,
            ]
        } else {
            [
                RequestComplete::DESCRIPTION,
                RequestCompleteWithErrorStatus::DESCRIPTION,
                RequestError::DESCRIPTION,
                RequestAbandoned::DESCRIPTION,
            ]
        };
        if !self.is_interested(&descriptions) {
            return Either::Left(self.inner.execute(input));
        }

        let uri = input.uri();
        let (scheme, default_port) = match uri.scheme_str() {
            Some(scheme) => match known_scheme(scheme) {
                Some((scheme, default_port)) => (Text::from(scheme), Some(default_port)),
                None => (Text::from(Arc::<str>::from(scheme)), None),
            },
            None => (Text::from(OTHER), None),
        };
        let authority = uri.authority().cloned();
        let headers = RequestAndResponseHeaders::new(
            client.request_header_fields.as_ref(),
            client.response_header_fields.as_ref(),
            input.headers(),
        );
        let mut guard = TelemetryDropGuard::new(
            ClientRequest {
                sink: self.sink.clone(),
                client: client.into_owned(),
                method: input.method().clone(),
                scheme,
                server_port: authority.as_ref().and_then(|authority| authority.port_u16().or(default_port)),
                authority,
                url_template: input.uri_template_label().map(UriTemplateLabel::into_cow),
                full_url: input.resolve_uri().ok().and_then(FullUrl::new),
                headers,
                request_body_buffer: RequestBodyBuffer::NotLogged,
            },
            &self.sink,
            &self.clock,
        );
        let request = &mut guard.request;
        if request.client.request_body_media_types.matches(input.headers()) {
            request.request_body_buffer = RequestBodyBuffer::new(&mut input, request.client.body_size_limit);
        }
        // The middleware resumes each panic that it catches and never polls the handler again, so the
        // handler does not need to be unwind safe. The handler can panic in the call too, because
        // `Execute` runs the handler closure in `execute`.
        let response = match catch_unwind(AssertUnwindSafe(|| self.inner.execute(input))) {
            Ok(response) => response,
            Err(payload) => {
                guard.emit(RequestEnd::Panic);
                resume_unwind(payload)
            }
        };
        Either::Right(async move {
            match AssertUnwindSafe(response).catch_unwind().await {
                Ok(Ok(response)) => {
                    let duration_secs = guard.elapsed_secs();
                    let request = &mut guard.request;
                    if let Some(headers) = &mut request.headers {
                        headers.set_response(request.client.response_header_fields.as_ref(), response.headers());
                    }
                    if request.client.response_body_media_types.matches(response.headers()) {
                        Ok(emit_with_response_body(guard, response, duration_secs))
                    } else {
                        guard.emit_with_duration(RequestEnd::Complete(response.status(), response.version(), None), duration_secs);
                        Ok(response)
                    }
                }
                Ok(Err(error)) => {
                    guard.emit(RequestEnd::Error(&error));
                    Err(error)
                }
                Err(payload) => {
                    guard.emit(RequestEnd::Panic);
                    resume_unwind(payload)
                }
            }
        })
    }
}

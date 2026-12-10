// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The body fields of the client and the server events: the logged text of a body, which each processor redacts
//! according to the data class of the body.

use std::fmt::{self, Formatter};
use std::ops::ControlFlow;

use data_privacy::{DataClass, RedactedDisplay, Redactor};
use observed::__private::{field_descriptor, log_field};
use observed::metadata::FieldDescriptor;
use observed::processing::FieldVisitorFn;
use observed::{Text, Value, VisitFields};

// The descriptors that `#[event]` gives the fields `request_body` and `response_body` with
// `#[dimension(log = "http.request.body.content")]` and `#[dimension(log = "http.response.body.content")]`.
static REQUEST_BODY: FieldDescriptor = field_descriptor("request_body", Some(log_field("http.request.body.content")), None);
static RESPONSE_BODY: FieldDescriptor = field_descriptor("response_body", Some(log_field("http.response.body.content")), None);

/// The field of a logged body: its text and its data class.
pub(crate) struct BodyField<'a> {
    descriptor: &'static FieldDescriptor,
    body: Option<(Text, &'a DataClass)>,
}

impl<'a> BodyField<'a> {
    /// The field `http.request.body.content`, with `text` if the layer logs the request body.
    pub(crate) fn request(text: Option<Text>, data_class: Option<&'a DataClass>) -> Self {
        Self {
            descriptor: &REQUEST_BODY,
            body: text.zip(data_class),
        }
    }

    /// The field `http.response.body.content`, with `text` if the layer logs the response body.
    pub(crate) fn response(text: Option<Text>, data_class: Option<&'a DataClass>) -> Self {
        Self {
            descriptor: &RESPONSE_BODY,
            body: text.zip(data_class),
        }
    }
}

impl VisitFields for BodyField<'_> {
    const CONTAINS_METRICS: bool = false;

    fn visit_fields(&self, visitor: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
        if let Some((text, data_class)) = &self.body {
            let value = |redactor: &dyn Redactor| {
                // If the redactor does not redact the class, the processor gets the text that all processors share,
                // without a copy.
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "A redactor that does not redact the class writes the same text into a copy, so the value is the same either way; the check only saves that copy.")]
                if redactor.redacts(data_class) {
                    Value::from_redacted(
                        &ClassifiedText {
                            text: text.as_str(),
                            data_class,
                        },
                        redactor,
                    )
                } else {
                    Value::from(text.clone())
                }
            };
            visitor(self.descriptor, &value)?;
        }
        ControlFlow::Continue(())
    }
}

/// A text and its data class. Unlike [`Sensitive`](data_privacy::Sensitive), which copies a value longer than 128 bytes,
/// it gives the text to the redactor without a copy.
struct ClassifiedText<'a> {
    text: &'a str,
    data_class: &'a DataClass,
}

impl RedactedDisplay for ClassifiedText<'_> {
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        redactor.redact(self.data_class, self.text, f)
    }
}

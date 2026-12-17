// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::convert::Infallible;

use bytesbuf::BytesView;
use bytesbuf_io::Write;

#[derive(Debug)]
pub(crate) struct FakeWrite {
    contents: BytesView,
}

impl FakeWrite {
    pub(crate) fn new() -> Self {
        Self {
            contents: BytesView::new(),
        }
    }

    pub(crate) fn into_contents(self) -> BytesView {
        self.contents
    }
}

impl Write for FakeWrite {
    type Error = Infallible;

    fn write(&mut self, data: BytesView) -> impl Future<Output = Result<(), Self::Error>> {
        self.contents.append(data);
        std::future::ready(Ok(()))
    }
}

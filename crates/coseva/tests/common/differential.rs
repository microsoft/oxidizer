// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[derive(Clone, Copy)]
pub(crate) struct Generator(pub(crate) u64);

impl Generator {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    /// The low bits of a power-of-two LCG repeat with a short period, so
    /// draw from the top 16 bits, which have the full period.
    pub(crate) fn below(&mut self, limit: usize) -> usize {
        let bytes = self.next().to_le_bytes();
        usize::from(u16::from_le_bytes([bytes[6], bytes[7]])) % limit
    }
}

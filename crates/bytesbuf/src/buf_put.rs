// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Append/write methods for [`BytesBuf`]. All `put_*` methods automatically reserve
//! capacity from the buffer's allocator when remaining capacity is insufficient.

use core::ptr;

use std_alloc::alloc::Allocator;

use crate::{BytesBuf, BytesView};

macro_rules! put_num_accessors {
    ($t:ty, $le:ident, $be:ident, $ne:ident) => {
        #[doc = concat!("Appends a `", stringify!($t), "` in little-endian byte order.\n\nAutomatically reserves capacity if needed.")]
        #[inline]
        pub fn $le(&mut self, value: $t) {
            self.put_slice(value.to_le_bytes());
        }

        #[doc = concat!("Appends a `", stringify!($t), "` in big-endian byte order.\n\nAutomatically reserves capacity if needed.")]
        #[inline]
        pub fn $be(&mut self, value: $t) {
            self.put_slice(value.to_be_bytes());
        }

        #[doc = concat!("Appends a `", stringify!($t), "` in native-endian byte order.\n\nAutomatically reserves capacity if needed.")]
        #[inline]
        pub fn $ne(&mut self, value: $t) {
            self.put_slice(value.to_ne_bytes());
        }
    };
}

impl<A: Allocator + Clone + Send + 'static> BytesBuf<A> {
    /// Appends a slice of bytes to the buffer.
    ///
    /// Automatically reserves capacity if needed.
    ///
    /// # Example
    ///
    /// ```
    /// use bytesbuf::BytesBuf;
    ///
    /// let mut buf = BytesBuf::new();
    /// buf.put_slice(b"Hello, ");
    /// buf.put_slice(b"world!");
    /// assert_eq!(buf.into_view(), b"Hello, world!");
    /// ```
    #[inline]
    pub fn put_slice(&mut self, src: impl AsRef<[u8]>) {
        let src = src.as_ref();
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "put_slice_slow performs zero allocations and zero writes for an empty slice.")]
        if src.is_empty() {
            return;
        }
        // #[gamma::skip(cond.always_true, tag = "optimization", reason = "Fast path delegates to put_slice_slow which performs the identical write.")]
        if !self.put_small(src) {
            self.put_slice_slow(src);
        }
    }

    #[cold]
    fn put_slice_slow(&mut self, mut src: &[u8]) {
        if self.remaining_capacity() < src.len() {
            // #[gamma::skip(expr.increment, tag = "non-contractual", reason = "Growing by one extra byte satisfies the capacity requirement with identical output.")]
            self.grow_for_write(src.len());
        }

        while !src.is_empty() {
            let dst = self.first_unfilled_slice();
            let to_copy_len = dst.len().min(src.len());
            debug_assert_ne!(to_copy_len, 0);

            let (to_copy, remainder) = src.split_at(to_copy_len);
            // SAFETY: Both are byte slices and `to_copy_len <= dst.len()`.
            unsafe {
                ptr::copy_nonoverlapping(to_copy.as_ptr(), dst.as_mut_ptr().cast::<u8>(), to_copy_len);
            }
            // SAFETY: We just initialized `to_copy_len` bytes.
            unsafe {
                self.advance(to_copy_len);
            }
            src = remainder;
        }
    }

    /// Appends an existing [`BytesView`] zero-copy.
    ///
    /// # Panics
    ///
    /// Panics if total buffer capacity would exceed `usize::MAX`.
    #[inline]
    pub fn put_bytes(&mut self, view: BytesView) {
        self.append(view);
    }

    /// Appends a single `u8` to the buffer.
    ///
    /// Automatically reserves capacity if needed.
    #[inline]
    pub fn put_byte(&mut self, value: u8) {
        self.put_slice([value]);
    }

    /// Appends `count` repetitions of `value`.
    ///
    /// Automatically reserves capacity if needed.
    pub fn put_byte_repeated(&mut self, value: u8, mut count: usize) {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "When count == 0, remaining_capacity() < 0 is false and the while loop executes zero times.")]
        if count == 0 {
            return;
        }
        if self.remaining_capacity() < count {
            // #[gamma::skip(expr.decrement, expr.increment, tag = "non-contractual", reason = "grow_for_write rounds up to >= 1 KiB blocks so +-1 on the growth hint produces identical output.")]
            self.grow_for_write(count);
        }

        while count > 0 {
            let dst = self.first_unfilled_slice();
            let to_fill_len = dst.len().min(count);
            debug_assert_ne!(to_fill_len, 0);

            // SAFETY: Writing `to_fill_len <= dst.len()` bytes into `MaybeUninit<u8>`.
            unsafe {
                ptr::write_bytes(dst.as_mut_ptr(), value, to_fill_len);
            }
            // SAFETY: We just initialized `to_fill_len` bytes.
            unsafe {
                self.advance(to_fill_len);
            }
            count = count.wrapping_sub(to_fill_len);
        }
    }

    put_num_accessors!(u16, put_u16_le, put_u16_be, put_u16_ne);
    put_num_accessors!(i16, put_i16_le, put_i16_be, put_i16_ne);
    put_num_accessors!(u32, put_u32_le, put_u32_be, put_u32_ne);
    put_num_accessors!(i32, put_i32_le, put_i32_be, put_i32_ne);
    put_num_accessors!(u64, put_u64_le, put_u64_be, put_u64_ne);
    put_num_accessors!(i64, put_i64_le, put_i64_be, put_i64_ne);
    put_num_accessors!(u128, put_u128_le, put_u128_be, put_u128_ne);
    put_num_accessors!(i128, put_i128_le, put_i128_be, put_i128_ne);
    put_num_accessors!(f32, put_f32_le, put_f32_be, put_f32_ne);
    put_num_accessors!(f64, put_f64_le, put_f64_be, put_f64_ne);
}

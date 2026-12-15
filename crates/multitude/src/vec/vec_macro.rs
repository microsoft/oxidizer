// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Construct an arena-backed [`Vec`](crate::vec::Vec).
///
/// Supports the empty, list, and repeat forms of `vec!`.
///
/// # Panics
///
/// Panics on allocation failure.
///
/// # Examples
///
/// ```
/// use multitude::Arena;
///
/// let arena = Arena::new();
/// let _v: multitude::vec::Vec<i32> = multitude::vec::vec![in &arena];
/// let v = multitude::vec::vec![in &arena; 1, 2, 3];
/// assert_eq!(&*v, &[1, 2, 3]);
/// let zeros = multitude::vec::vec![in &arena; 0_u32; 5];
/// assert_eq!(&*zeros, &[0, 0, 0, 0, 0]);
/// ```
#[doc(hidden)]
#[macro_export]
macro_rules! __multitude_vec {
    (in $arena:expr) => {{
        $crate::__private::MacroArena::alloc_vec($arena)
    }};
    (in $arena:expr; $elem:expr; $n:expr) => {{
        let __multitude_n: ::core::primitive::usize = $n;
        $crate::__private::MacroArena::alloc_vec_from_elem($arena, $elem, __multitude_n)
    }};
    (in $arena:expr; $($x:expr),+ $(,)?) => {{
        let __multitude_arr = [$($x),+];
        let mut __multitude_buf =
            $crate::__private::MacroArena::alloc_vec_with_capacity($arena, __multitude_arr.len());
        for __multitude_item in __multitude_arr {
            __multitude_buf.push(__multitude_item);
        }
        __multitude_buf
    }};
}

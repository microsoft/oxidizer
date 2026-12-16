// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
#![allow(
    clippy::allow_attributes,
    clippy::clone_on_ref_ptr,
    clippy::unwrap_used,
    clippy::assertions_on_result_states,
    clippy::cast_possible_truncation,
    clippy::collection_is_never_read,
    clippy::items_after_statements,
    clippy::many_single_char_names,
    clippy::borrow_as_ptr,
    clippy::doc_markdown,
    clippy::cast_precision_loss,
    reason = "test and benchmark code"
)]

//! Shared setup and operation bodies for allocation and fat-pointer benchmarks.

mod metadata;
mod operations;

pub(crate) use operations::{
    CAP, Obj, alloc_uninit, alloc_val, alloc_with, arc_clone, arc_uninit, arc_unsize, arc_val, arc_with, box_uninit, box_unsize, box_val,
    box_with, multi_box_val, multi_box_val_miss, multi_box_val_spread, plurality_box, plurality_multi_box, rc_clone, rc_uninit, rc_val,
    rc_with, setup_arc, setup_multi_pool, setup_multi_pool_miss, setup_multi_pool_spread, setup_plurality, setup_plurality_multi,
    setup_pool, setup_rc, setup_std_box, std_box,
};

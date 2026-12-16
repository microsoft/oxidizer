// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Reuse the allocation fixture through the public Block and BlockRef APIs.
mod std_alloc_block;

mod memory;

pub(crate) use memory::TestMemory;

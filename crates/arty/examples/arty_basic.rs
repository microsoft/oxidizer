// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs an async `main` function on an Arty runtime.

#[arty::main]
async fn main() {
    println!("Hello from Arty!");
}

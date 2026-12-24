//! The `TS` derive rein-protocol uses when it is not generating TypeScript.
//!
//! `ts_rs::TS` generates code for each of the protocol's ~700 types, and only
//! rein-protocol's `bindings` test calls it. Compiling it into every daemon,
//! relay and test build cost more than the rest of rein-protocol, so the real
//! derive sits behind that crate's `ts` feature and this one stands in for it.

use proc_macro::TokenStream;

/// Accepts what `ts_rs::TS` accepts, `#[ts(...)]` attributes included.
#[proc_macro_derive(TS, attributes(ts))]
pub fn derive_nothing(_item: TokenStream) -> TokenStream {
    TokenStream::new()
}

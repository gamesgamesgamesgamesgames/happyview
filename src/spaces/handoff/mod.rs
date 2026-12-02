//! Moving a space whose DID this instance created to another PDS, with this
//! instance kept as its managing app (HAP-588 phase c).
//!
//! The space keeps its DID and every `at:space/<did>/…` address. Its DID
//! becomes an account on the other PDS, which hosts the space; this instance
//! answers that host's `checkAccess` from the member list it keeps, and keeps
//! indexing the space as a syncer.
//!
//! [`crate::spaces::authority::Hosting`] records where the space stands:
//! `hosted`, `handing_off` (still hosted here, taking no writes) or
//! `delegated` (hosted elsewhere).

pub mod store;
pub mod target;

#[cfg(test)]
mod tests;

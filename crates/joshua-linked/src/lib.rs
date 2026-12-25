//! No code: this crate carries the opt-in joshua backend that requires an
//! external build toolkit (CUDA / `nvcc`), so `a206-joshua` can depend on it
//! off macOS alone. A crate cannot name the same dependency as both required
//! and optional, and Cargo features cannot be chosen per target; a target
//! dependency can, and its features join the one joshua build every crate shares.

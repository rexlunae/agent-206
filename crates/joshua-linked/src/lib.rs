//! No code: this crate only carries the joshua backends that are linked at
//! build time (CUDA, OpenCL), so `a206-joshua` can depend on it off macOS
//! alone. A crate cannot name the same dependency twice, and Cargo features
//! cannot be chosen per target; a dependency can, and its features join the
//! one joshua build every crate shares.

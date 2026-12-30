//! Native code for the tests, if it is built in (`--features jit`).
#![allow(dead_code)]

use ppc_vp::Ppc;

#[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
mod built_in {
    use super::Ppc;
    use ppc_vp::jit::{Jit, JitTables};
    use vp_jit::hosted::HostedCode;

    pub struct Native(HostedCode, Box<std::mem::MaybeUninit<JitTables>>);
    impl Native {
        pub fn new() -> Self {
            Native(
                HostedCode::new(1 << 22).expect("code memory"),
                Box::new_uninit(),
            )
        }
        /// `ppc` gets some, for blocks that have been interpreted `hot` times.
        pub fn give<'a>(&'a mut self, ppc: &mut Ppc<'a>, hot: u8) {
            let tables = JitTables::new(&mut self.1);
            let mut jit = Jit::new(&mut self.0, tables).expect("native code");
            jit.hot = hot;
            ppc.jit = Some(jit);
        }
        /// Instructions between two looks at whether code has changed.
        pub fn epoch(ppc: &Ppc) -> u32 {
            match ppc.jit {
                Some(_) => ppc_vp::jit::EPOCH,
                None => ppc_vp::cache::EPOCH,
            }
        }
        /// Blocks of either kind whose code had changed without a word.
        pub fn stale(ppc: &Ppc) -> u64 {
            ppc.cache.stale + ppc.jit.as_ref().map_or(0, |jit| jit.stats().changed)
        }
        /// How many instructions it ran.
        pub fn ran(ppc: &Ppc) -> u64 {
            let stats = ppc.jit.as_ref().unwrap().stats();
            assert_eq!(stats.rejected, 0);
            stats.instructions - stats.calls
        }
    }
}
#[cfg(not(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64"))))]
mod built_in {
    use super::Ppc;

    pub struct Native;
    impl Native {
        pub fn new() -> Self {
            Native
        }
        pub fn give<'a>(&'a mut self, _: &mut Ppc<'a>, _: u8) {}
        pub fn epoch(_: &Ppc) -> u32 {
            ppc_vp::cache::EPOCH
        }
        pub fn stale(ppc: &Ppc) -> u64 {
            ppc.cache.stale
        }
        pub fn ran(_: &Ppc) -> u64 {
            u64::MAX >> 32
        }
    }
}
pub use built_in::Native;

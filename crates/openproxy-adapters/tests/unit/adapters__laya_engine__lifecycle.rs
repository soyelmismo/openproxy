use super::*;

crate::adapters::native_engine_common::define_supervisor_tests!(
    SystemOneRequest,
    SystemOneResponse,
    Settings,
    "requires local Laya weights, server binary and Linux Landlock ABI 3"
);

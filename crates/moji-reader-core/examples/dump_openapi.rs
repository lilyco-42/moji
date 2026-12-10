//! 把 OpenAPI 3.1 契约打到 stdout。
//!
//! 用法：`cargo run -p moji-reader-core --features openapi --example dump_openapi > specs/openapi.json`
//! 这样前端可以离线生成类型（CI 里不需要起服务、也不需要令牌）。
fn main() {
    print!("{}", moji_reader_core::openapi::json());
}

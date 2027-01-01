#[allow(dead_code)]
#[path = "../../psp/examples/bench-arcade.rs"]
mod bench;

fn main() {
    bench::bench(Some(Box::new(psp_gl::fast::FastRenderer::new().unwrap())));
}

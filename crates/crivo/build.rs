// The dashboard embeds `web/dist` at compile time. Rebuild when it changes,
// so a fresh `npm run build` is never shipped with a stale binary.
fn main() {
    println!("cargo:rerun-if-changed=../../web/dist");
}

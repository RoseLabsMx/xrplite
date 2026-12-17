use serde_json::Value;
use std::path::PathBuf;

pub fn fixture() -> Value {
    serde_json::from_str(include_str!("../../tests/fixtures/votes.json")).unwrap()
}
pub fn bytes(x: &Value) -> Vec<u8> {
    let s = x.as_str().unwrap();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
pub struct Paths(pub PathBuf, pub PathBuf);
impl Paths {
    pub fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "xrplite-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root.join("data"), root.join("guard"))
    }
}
impl Drop for Paths {
    fn drop(&mut self) {
        std::fs::remove_dir_all(self.0.parent().unwrap()).unwrap();
    }
}

pub fn rpc_data() -> Value {
    serde_json::from_str(include_str!("../../tests/fixtures/rpc.json")).unwrap()
}

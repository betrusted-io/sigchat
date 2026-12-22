use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-changed=.");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let build_s = std::env::var("SOURCE_DATE_EPOCH").unwrap_or_else(|_| {
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock before 1970").as_secs().to_string()
    });
    println!("cargo:rustc-env=SIGCHAT_BUILD_UNIX_S={}", build_s);
}

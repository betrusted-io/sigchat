use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const TEXTS: &str = "../../locales/i18n.json";

fn main() {
    println!("cargo:rerun-if-changed=.");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let build_s = std::env::var("SOURCE_DATE_EPOCH").unwrap_or_else(|_| {
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock before 1970").as_secs().to_string()
    });
    println!("cargo:rustc-env=SIGCHAT_BUILD_UNIX_S={}", build_s);

    println!("cargo:rerun-if-changed={TEXTS}");
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("texts.rs");
    std::fs::write(out, texts_macro(&std::fs::read_to_string(TEXTS).unwrap())).unwrap();
}

fn texts_macro(json: &str) -> String {
    let texts: BTreeMap<String, BTreeMap<String, String>> = serde_json::from_str(json).unwrap();
    let mut code = String::from("#[macro_export]\nmacro_rules! t {\n");
    for (key, langs) in texts {
        code += &format!("    ({key:?}, $lang:expr) => {{\n        match $lang {{\n");
        for (lang, text) in langs {
            code += &format!("            {lang:?} => {text:?},\n");
        }
        code += "            lang => panic!(\"Missing language: {}\", lang),\n        }\n    };\n";
    }
    code + "}\n"
}

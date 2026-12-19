fn main() {
    // sqlx::migrate! embeds the directory at compile time, including new files.
    println!("cargo:rerun-if-changed=migrations");
}

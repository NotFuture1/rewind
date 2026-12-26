fn main() {
    println!("cargo:rerun-if-changed=native/nvenc.c");
    cc::Build::new().file("native/nvenc.c").include("native").warnings(false).compile("rwnvenc");
}

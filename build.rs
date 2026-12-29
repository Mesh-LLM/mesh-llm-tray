//! Gives the program a name and a version that Windows can show: in Task
//! Manager, in its startup list and in the file's properties.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    name_the_program();
}

#[cfg(windows)]
fn name_the_program() {
    let mut resource = winresource::WindowsResource::new();
    // The version comes from Cargo.toml.
    resource
        .set("ProductName", "MeshLLM")
        .set("FileDescription", "MeshLLM tray");
    if let Err(error) = resource.compile() {
        // A build without the Windows SDK's resource compiler still works.
        println!("cargo:warning=the program has no name or version: {error}");
    }
}

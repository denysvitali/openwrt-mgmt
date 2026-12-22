fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = "../../proto";
    let files = [
        "openwrt_mgmt/agent/v1/agent.proto",
        "openwrt_mgmt/portal/v1/portal.proto",
    ];
    println!("cargo::rerun-if-changed={root}");
    // protox is a protobuf compiler in Rust, so no protoc is needed.
    prost_build::Config::new().compile_fds(protox::compile(files, [root])?)?;
    Ok(())
}

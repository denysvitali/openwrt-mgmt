fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = "../../proto";
    let file = "openwrt_mgmt/agent/v1/agent.proto";
    println!("cargo::rerun-if-changed={root}");
    // protox is a protobuf compiler in Rust, so no protoc is needed.
    prost_build::Config::new().compile_fds(protox::compile([file], [root])?)?;
    Ok(())
}

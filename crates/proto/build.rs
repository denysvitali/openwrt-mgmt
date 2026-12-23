use protox::prost::Message;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = "../../proto";
    let files = [
        "opentelemetry/proto/metrics/v1/metrics.proto",
        "openwrt_mgmt/agent/v1/agent.proto",
        "openwrt_mgmt/portal/v1/portal.proto",
        "openwrt_mgmt/settings/v1/settings.proto",
    ];
    println!("cargo::rerun-if-changed={root}");
    // protox is a protobuf compiler in Rust, so no protoc is needed.
    let descriptors = protox::compile(files, [root])?;
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR")?);
    std::fs::write(out.join("descriptors.bin"), descriptors.encode_to_vec())?;
    prost_build::Config::new()
        .enable_type_names()
        // Much larger than the others.
        .boxed(".openwrt_mgmt.agent.v1.AgentMessage.body.report")
        // They contain drawings that look like code to rustdoc and clippy.
        .disable_comments([".opentelemetry"])
        .compile_fds(descriptors)?;
    Ok(())
}

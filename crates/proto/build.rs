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
    prost_build::Config::new()
        // They contain drawings that look like code to rustdoc and clippy.
        .disable_comments([".opentelemetry"])
        .compile_fds(protox::compile(files, [root])?)?;
    Ok(())
}

# The portal server. Keep the versions in step with mise.toml.
FROM bufbuild/buf:1.76.0@sha256:d81ef436d89faaffda2f5241ebccc9e4a5a9c3aed626a2dab1a54086b01487ed AS buf

FROM node:24.24.0-alpine@sha256:deb5d6677935319519001805859a80efb24b45a7e9e291f574809f3b938eba6f AS web
COPY --from=buf /usr/local/bin/buf /usr/local/bin/buf
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-fund --no-audit
COPY proto ../proto
COPY web ./
RUN buf generate && npx tsc && npx vite build

FROM rust:1.100.1-alpine@sha256:1906bb6dd3d6de828a5b0707f06fb35c1f1de4e79c3bceb0193df54e7caa6d32 AS server
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY proto proto
COPY crates crates
COPY --from=web /src/web/dist web/dist
RUN cargo build --release --locked -p openwrt-mgmt-server

FROM alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf
# Links the package to the repository, whose CI may then push to it.
LABEL org.opencontainers.image.source=https://github.com/denysvitali/openwrt-mgmt
COPY --from=server /src/target/release/openwrt-mgmt-server /usr/local/bin/
# The version that sites with rolling updates get. Its packages have to exist.
ARG ROLLING_AGENT=
ENV ROLLING_AGENT=$ROLLING_AGENT
USER 10001:10001
ENTRYPOINT ["openwrt-mgmt-server"]

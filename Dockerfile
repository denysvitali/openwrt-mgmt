# The portal server. Keep the versions in step with mise.toml.
FROM bufbuild/buf:1.76.0 AS buf

FROM node:24.24.0-alpine AS web
COPY --from=buf /usr/local/bin/buf /usr/local/bin/buf
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-fund --no-audit
COPY proto ../proto
COPY web ./
RUN buf generate && npx tsc && npx vite build

FROM rust:1.100.1-alpine AS server
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY proto proto
COPY crates crates
COPY --from=web /src/web/dist web/dist
RUN cargo build --release --locked -p openwrt-mgmt-server

FROM alpine:3.24
# Links the package to the repository, whose CI may then push to it.
LABEL org.opencontainers.image.source=https://github.com/denysvitali/openwrt-mgmt
COPY --from=server /src/target/release/openwrt-mgmt-server /usr/local/bin/
# The version that sites with rolling updates get. Its packages have to exist.
ARG ROLLING_AGENT=
ENV ROLLING_AGENT=$ROLLING_AGENT
USER 10001:10001
ENTRYPOINT ["openwrt-mgmt-server"]

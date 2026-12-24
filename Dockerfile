# Multi-stage build for static musl magpie-lite / magpie-external binaries and
# runtime image (compatible with Linux amd64 and arm64, including Kylin V10).
#
# Build ARM64 container image:
#   docker buildx build --platform linux/arm64 --build-arg BINARY=magpie-lite -t magpie-lite:arm64 .
#
# Export standalone static tarball contents (bin/ + web/) for ARM64:
#   docker buildx build --platform linux/arm64 --build-arg BINARY=magpie-lite \
#     --target export --output type=local,dest=./dist/arm64 .

FROM node:24-alpine AS ui-builder
WORKDIR /src/crates/app
COPY crates/app/package.json crates/app/package-lock.json ./
RUN npm ci
COPY crates/app/ui ./ui
RUN npm run build

FROM rust:1.99.1-alpine AS rust-builder
ARG BINARY=magpie-lite
RUN apk add --no-cache musl-dev gcc make
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN case "$(uname -m)" in \
      aarch64|arm64) TARGET=aarch64-unknown-linux-musl ;; \
      x86_64|amd64)  TARGET=x86_64-unknown-linux-musl ;; \
      *) echo "unsupported arch: $(uname -m)" >&2; exit 1 ;; \
    esac \
    && rustup target add "$TARGET" \
    && RUSTFLAGS="-C target-feature=+crt-static" \
       cargo build --locked --release --target "$TARGET" -p "$BINARY" \
    && install -D -m 755 "target/$TARGET/release/$BINARY" "/out/bin/$BINARY" \
    && ln -sf "/out/bin/$BINARY" /out/bin/magpie-gateway

FROM scratch AS export
COPY --from=rust-builder /out/bin /bin
COPY --from=ui-builder /src/crates/app/ui/dist /web

FROM alpine:3.21 AS runtime
ARG BINARY=magpie-lite
RUN apk add --no-cache ca-certificates curl tzdata \
    && addgroup -S magpie && adduser -S -G magpie -h /var/lib/magpie magpie \
    && mkdir -p /opt/magpie/bin /opt/magpie/web /var/lib/magpie \
    && chown -R magpie:magpie /var/lib/magpie

COPY --from=rust-builder /out/bin/ /opt/magpie/bin/
COPY --from=ui-builder /src/crates/app/ui/dist /opt/magpie/web

ENV MAGPIE_BIN="/opt/magpie/bin/${BINARY}" \
    MAGPIE_CONFIG="/var/lib/magpie/config.toml" \
    MAGPIE_HOST="0.0.0.0" \
    MAGPIE_PORT="3426"

WORKDIR /var/lib/magpie
VOLUME ["/var/lib/magpie"]
EXPOSE 3426
USER magpie

HEALTHCHECK --interval=15s --timeout=3s --start-period=5s --retries=3 \
  CMD curl -fsS "http://127.0.0.1:${MAGPIE_PORT}/health" >/dev/null || exit 1

ENTRYPOINT ["/bin/sh", "-c", "exec \"$MAGPIE_BIN\" --config \"$MAGPIE_CONFIG\" serve --host \"$MAGPIE_HOST\" --port \"$MAGPIE_PORT\""]

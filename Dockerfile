# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Pagemeter container image: a static musl binary on distroless (non-root).
#
#   docker build -t pagemeter .
#   docker run -d -p 8080:8080 -v pagemeter-data:/data pagemeter
#
# Builds natively for the build platform (linux/amd64 or linux/arm64), e.g.
#   docker buildx build --platform linux/arm64 -t pagemeter .
#
# Distroless has no shell or curl, so the image defines no HEALTHCHECK: point
# your orchestrator's HTTP check at /healthz (liveness) and /readyz.

FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
# Alpine's Rust targets musl and links statically by default.
RUN cargo build --release --locked \
 && cp target/release/pagemeter /pagemeter \
 && mkdir -p /data

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /pagemeter /pagemeter
# distroless :nonroot runs as uid/gid 65532; /data must be writable by it.
COPY --from=build --chown=65532:65532 /data /data
ENV PAGEMETER_DB=/data/pagemeter.db \
    PAGEMETER_LISTEN=0.0.0.0:8080
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["/pagemeter"]
CMD ["serve"]

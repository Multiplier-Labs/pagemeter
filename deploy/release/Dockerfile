# SPDX-License-Identifier: MIT OR Apache-2.0
# Release image (used by .github/workflows/release.yml): packages the
# reproducible static binaries the release already built, one per
# architecture, instead of compiling again (slow under emulation). The
# result matches the root Dockerfile's runtime stage.
FROM gcr.io/distroless/static-debian12:nonroot
ARG TARGETARCH
COPY dist/${TARGETARCH}/pagemeter /pagemeter
COPY --chown=65532:65532 dist/data /data
ENV PAGEMETER_DB=/data/pagemeter.db \
    PAGEMETER_LISTEN=0.0.0.0:8080
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["/pagemeter"]
CMD ["serve"]

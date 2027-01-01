# SPDX-License-Identifier: GPL-3.0-or-later
# Native Linux amd64 and arm64 builds. Both base digests pin multi-platform indexes.
FROM docker.io/library/rust@sha256:caa025454039d15b7ee1b7b546feda744fd691614fb9a9299c92b33459e0d7de AS builder
RUN apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && touch src/main.rs && cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')"
COPY src/ src/
COPY get.sh ./
COPY deploy/matter-gw.service deploy/matter-gw.service
# Keep dependencies warm when building a newer revision in the same checkout.
RUN --mount=type=cache,target=/build/target,id=matterscout-cargo,sharing=locked \
    touch src/main.rs && cargo build --offline --locked --release --jobs 2 \
    && install -m 755 target/release/matter-gw /build/matter-gw
RUN apt-get update && apt-get install -y --no-install-recommends python3 \
    && rm -rf /var/lib/apt/lists/*
COPY tools/rust_notices.py tools/rust_notices.py
RUN python3 tools/rust_notices.py /build/notices/RUST-NOTICES.txt --rust-library

# The downloadable installer contains this application layer. Podman obtains
# the third-party base from the same pinned digest as a source build.
FROM scratch AS app
COPY --from=builder /build/matter-gw /payload/usr/local/libexec/matter-gw
COPY --chmod=0755 deploy/image-cli /payload/usr/local/bin/matterscout
COPY --chmod=0755 deploy/image-entrypoint /payload/usr/local/bin/matterscout-entrypoint
COPY LICENSE THIRD_PARTY.md docs/ubuntu-sources.md src/native/LICENSE-rs-matter src/native/trust/NOTICE-connectedhomeip /payload/usr/local/share/doc/matterscout/
COPY --from=builder /build/notices/ /payload/usr/local/share/doc/matterscout/
COPY deploy/notices/ /payload/usr/local/share/doc/matterscout/runtime/

# Keep this digest in sync with src/stack.rs for native builds.
FROM docker.io/openthread/border-router@sha256:bf4c90f23032478f2fb39ff78c163e176e29b9bacea9023e2a73625e095f4371
LABEL org.opencontainers.image.title="MatterScout" \
      org.opencontainers.image.description="Local Matter controller and Thread border router" \
      org.opencontainers.image.source="https://github.com/8ff/MatterScout" \
      org.opencontainers.image.documentation="https://github.com/8ff/MatterScout#try-it-without-hardware" \
      org.opencontainers.image.licenses="GPL-3.0-or-later" \
      org.opencontainers.image.version="0.1.6"
WORKDIR /work
RUN rm -f /etc/s6-overlay/s6-rc.d/user/contents.d/otbr-web \
    && mkdir -p /work/state /host /usr/local/libexec /usr/local/share/doc/matterscout \
    && test -x /usr/bin/setpriv && test -x /usr/sbin/ot-ctl
COPY --from=app /payload/ /
ENV OT_REST_LISTEN_ADDR=127.0.0.1 OT_INFRA_IF=tap0 OT_LOG_LEVEL=4 \
    OT_RCP_DEVICE="spinel+hdlc+uart:///dev/slzb07?uart-baudrate=460800&uart-flow-control&uart-exclusive" \
    S6_CMD_WAIT_FOR_SERVICES_MAXTIME=60000
ENTRYPOINT ["/usr/local/bin/matterscout-entrypoint"]
# Start the web UI. The host launcher supplies the radio and state for live operation.
CMD ["start"]

# Proton Mail Bridge, headless, from Proton's own release package.
FROM debian:trixie-slim AS fetch
ARG BRIDGE_VERSION=3.27.3
ARG BRIDGE_SHA256=145fb0ebdf1a90698b0f2e96b5b727f781b51a6f4495480eb0423b21b1ee6b92
RUN apt-get update && apt-get install -y --no-install-recommends rpm2cpio cpio
ADD --checksum=sha256:${BRIDGE_SHA256} https://github.com/ProtonMail/proton-bridge/releases/download/v${BRIDGE_VERSION}/protonmail-bridge-${BRIDGE_VERSION}-1.x86_64.rpm /tmp/bridge.rpm
RUN mkdir /out && cd /out && rpm2cpio /tmp/bridge.rpm | cpio -idm ./usr/lib/protonmail/bridge/bridge

FROM debian:trixie-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates gnupg pass socat tini libfido2-1 libsecret-1-0 libglib2.0-0t64 \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 1000 --create-home bridge
# The bridge program itself, not Proton's launcher: the launcher would swap in
# self-downloaded updates. Updating here means a new version and checksum above.
COPY --from=fetch /out/usr/lib/protonmail/bridge/bridge /usr/local/bin/bridge
COPY entrypoint.sh /usr/local/bin/entrypoint.sh
USER bridge
WORKDIR /home/bridge
VOLUME /home/bridge
ENTRYPOINT ["tini", "--", "/usr/local/bin/entrypoint.sh"]
CMD ["serve"]

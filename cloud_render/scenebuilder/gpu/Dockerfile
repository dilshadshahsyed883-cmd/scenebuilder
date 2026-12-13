# syntax=docker/dockerfile:1.7
# CUDA/NVENC hybrid candidate for Salad.
# The native concat-cli / Rust wgpu / Vulkan / Mesa renderer is retired.
# This image DOES NOT modify Salad configuration or deploy to VPS.
# Compile the shared animation generator and title glyph painter only.
# The retired Rust video renderer remains excluded; CUDA owns frame composition.
FROM rust:1.93-bookworm AS motion-generator
WORKDIR /src
COPY upstream/src/ ./
RUN cargo build --locked --release -p concat-project --bin concat-motion-expand
RUN cargo build --locked --release -p concat-text --bin concat-title-raster

FROM ubuntu:24.04
ARG DEBIAN_FRONTEND=noninteractive
ARG SOURCE_SHA=unknown
ARG NODE_VERSION=22.19.0
ARG HYPERFRAMES_VERSION=0.10.40
ENV CONCAT_SOURCE_SHA=$SOURCE_SHA
LABEL org.opencontainers.image.revision=$SOURCE_SHA
# Native Concat project schema pin; Rust/Slint is compiled ONLY for Windows editor.
LABEL org.opencontainers.image.concat-upstream-commit="79116bd0f9a103c633d888603ad27890e929dbdc"
LABEL org.opencontainers.image.concat-project-schema="1,2"
LABEL org.opencontainers.image.concat-renderer="cuda-hybrid-v1"

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl xz-utils python3 python3-venv ffmpeg \
    libnss3 libatk1.0-0t64 libatk-bridge2.0-0t64 libx11-xcb1 libxcomposite1 \
    libxdamage1 libxrandr2 libgbm1 libasound2t64 libxshmfence1 libxkbcommon0 \
    libgtk-3-0t64 libdrm2 libatspi2.0-0t64 libpango-1.0-0 libcairo2 \
    libxfixes3 libxext6 libxrender1 libxss1 libcups2t64 \
    fonts-liberation fonts-noto-core fonts-noto-color-emoji \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /worker/jobs /worker/outputs /worker/state /worker/.config /worker/.local/share \
       /worker/.cache/puppeteer /worker/.cache/ms-playwright /worker/.cache/hyperframes \
    && chmod 700 /worker /worker/.cache /worker/.cache/puppeteer /worker/.cache/ms-playwright /worker/.cache/hyperframes \
    && chown -R 10001:10001 /worker

COPY --from=motion-generator /src/target/release/concat-motion-expand /usr/local/bin/concat-motion-expand
COPY --from=motion-generator /src/target/release/concat-title-raster /usr/local/bin/concat-title-raster
# Pin Node and HyperFrames to the local integration's supported runtime. Verify
# the Node archive against the upstream published checksum manifest.
RUN set -eu; \
    curl -fsSLO "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-x64.tar.xz"; \
    curl -fsSLO "https://nodejs.org/dist/v${NODE_VERSION}/SHASUMS256.txt"; \
    grep " node-v${NODE_VERSION}-linux-x64.tar.xz$" "SHASUMS256.txt" | sha256sum -c -; \
    mkdir -p /opt/node; \
    tar -xJf "node-v${NODE_VERSION}-linux-x64.tar.xz" --strip-components=1 -C /opt/node; \
    export PATH="/opt/node/bin:$PATH"; \
    HOME=/worker HYPERFRAMES_CACHE_DIR=/worker/.cache/hyperframes PUPPETEER_CACHE_DIR=/worker/.cache/puppeteer PLAYWRIGHT_BROWSERS_PATH=/worker/.cache/ms-playwright HYPERFRAMES_NO_TELEMETRY=1 DO_NOT_TRACK=1 \
      /opt/node/bin/npm install --global --prefix /opt/node --no-audit --no-fund "hyperframes@${HYPERFRAMES_VERSION}"; \
    /opt/node/bin/node -e "const p=require('/opt/node/lib/node_modules/hyperframes/package.json'); if(p.version !== '${HYPERFRAMES_VERSION}') process.exit(1)"; \
    rm -f "node-v${NODE_VERSION}-linux-x64.tar.xz" "SHASUMS256.txt"; \
    chown -R 10001:10001 /worker/.cache
# HyperFrames checks that its cache is private to the invoking user. Install the
# pinned headless shell as the same unprivileged account that runs the worker.
USER 10001:10001
RUN set -eu; \
    PATH="/opt/node/bin:$PATH" HOME=/worker PUPPETEER_CACHE_DIR=/worker/.cache/puppeteer PLAYWRIGHT_BROWSERS_PATH=/worker/.cache/ms-playwright HYPERFRAMES_NO_TELEMETRY=1 DO_NOT_TRACK=1 \
      /opt/node/bin/hyperframes browser ensure; \
    test -n "$(find /worker/.cache/hyperframes/chrome -type f -name chrome-headless-shell -perm -111 -print -quit)"
USER root
COPY cloud_render/scenebuilder/hybrid/ /opt/app/cloud_render/scenebuilder/hybrid/
COPY upstream/src/crates/concat-effects/cinematic-luts/ /opt/app/cloud_render/scenebuilder/hybrid/cinematic_luts/
COPY upstream/src/crates/concat-text/fonts/HankenGrotesk-SemiBold.ttf /opt/app/cloud_render/scenebuilder/hybrid/HankenGrotesk-SemiBold.ttf
COPY upstream/src/crates/concat-text/fonts/ /opt/app/cloud_render/scenebuilder/hybrid/fonts/
# Retry the entire resolver/download invocation: pip's HTTP retry alone
# does not cover a truncated but successful JSON package-index response.
# Keep all existing pins and the binary-only policy; never mask final failure.
RUN set -eu; \
    python3 -m venv /opt/venv; \
    for attempt in 1 2 3 4; do \
      if /opt/venv/bin/python -m pip install --no-cache-dir --only-binary=:all: --retries 5 --timeout 60 \
         -r /opt/app/cloud_render/scenebuilder/hybrid/requirements-codec.txt \
         -r /opt/app/cloud_render/scenebuilder/hybrid/requirements-captions.txt \
         -r /opt/app/cloud_render/scenebuilder/hybrid/requirements-asr.txt \
         nvidia-cuda-runtime-cu12==12.8.90 nvidia-cuda-nvrtc-cu12==12.8.93; then \
        break; \
      fi; \
      if [ "$attempt" -eq 4 ]; then echo "GPU dependency installation failed after four attempts" >&2; exit 1; fi; \
      echo "GPU dependency installation failed on attempt $attempt; retrying" >&2; \
      sleep "$((attempt * 10))"; \
    done; \
    /opt/venv/bin/python -m pip check
# Preseed the desktop's default small ASR model. A BuildKit secret may
# provide HF_TOKEN without persisting credentials in any image layer. Retry
# the Hub's explicit rate-limit window instead of failing on a transient 429.
RUN --mount=type=secret,id=hf_token,required=false \
    set -eu; \
    if [ -s /run/secrets/hf_token ]; then export HF_TOKEN="$(cat /run/secrets/hf_token)"; fi; \
    for attempt in 1 2 3 4 5; do \
      if /opt/venv/bin/python -c "from faster_whisper import download_model; download_model('small', cache_dir='/worker/asr-models')"; then \
        break; \
      fi; \
      if [ "$attempt" -eq 5 ]; then echo "Pinned Whisper model download failed after five attempts" >&2; exit 1; fi; \
      echo "Hugging Face model download failed on attempt $attempt; retrying after rate-limit backoff" >&2; \
      sleep 150; \
    done; \
    chown -R 10001:10001 /worker/asr-models
ENV CONCAT_ASR_MODEL_CACHE=/worker/asr-models
ENV HOME=/worker
ENV PATH=/opt/node/bin:/opt/venv/bin:$PATH
ENV HYPERFRAMES_NO_TELEMETRY=1
ENV DO_NOT_TRACK=1
ENV NO_COLOR=1
ENV HYPERFRAMES_CACHE_DIR=/worker/.cache/hyperframes
ENV PUPPETEER_CACHE_DIR=/worker/.cache/puppeteer
ENV PLAYWRIGHT_BROWSERS_PATH=/worker/.cache/ms-playwright
ENV LD_LIBRARY_PATH=/opt/venv/lib/python3.12/site-packages/nvidia/cublas/lib:/opt/venv/lib/python3.12/site-packages/nvidia/cudnn/lib:/opt/venv/lib/python3.12/site-packages/nvidia/cuda_runtime/lib:/opt/venv/lib/python3.12/site-packages/nvidia/cuda_nvrtc/lib:/usr/local/nvidia/lib64
COPY cloud_render/scenebuilder/project_bundle.py /opt/app/cloud_render/scenebuilder/project_bundle.py
# Reuse the verified complete-worker packaging fix, including acceptance CLI.
COPY cloud_render/scenebuilder/gpu/ /opt/app/cloud_render/scenebuilder/gpu/
COPY upstream/src/crates/concat/text-presets/ /opt/app/cloud_render/scenebuilder/gpu/text-presets/

# Compile-time software capability gate. The live RTX 3060 Ti and NVIDIA
# decode/encode libraries must still be verified by a real Salad render.
RUN ffmpeg -hide_banner -decoders 2>/dev/null | grep -q mjpeg_cuvid \
    && ffmpeg -hide_banner -decoders 2>/dev/null | grep -q h264_cuvid \
    && ffmpeg -hide_banner -filters 2>/dev/null | grep -q scale_cuda \
    && ffmpeg -hide_banner -filters 2>/dev/null | grep -q hwupload_cuda \
    && ffmpeg -hide_banner -filters 2>/dev/null | grep -q overlay_cuda \
    && ffmpeg -hide_banner -encoders 2>/dev/null | grep -q h264_nvenc \
    && command -v ffprobe \
    && command -v node \
    && command -v hyperframes \
    && printf '%s' '{"version":2,"timelines":[]}' | concat-motion-expand > /dev/null

ENV PYTHONPATH=/opt/app
ENV PYTHONUNBUFFERED=1
ENV NVIDIA_VISIBLE_DEVICES=all
ENV NVIDIA_DRIVER_CAPABILITIES=compute,utility,video,graphics
ENV PORT=8080
ENV HOME=/worker
ENV XDG_CONFIG_HOME=/worker/.config
ENV XDG_DATA_HOME=/worker/.local/share

WORKDIR /worker
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["python3", "-m", "cloud_render.scenebuilder.gpu.worker"]

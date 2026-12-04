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
ENV CONCAT_SOURCE_SHA=$SOURCE_SHA
LABEL org.opencontainers.image.revision=$SOURCE_SHA
# Native Concat project schema pin; Rust/Slint is compiled ONLY for Windows editor.
LABEL org.opencontainers.image.concat-upstream-commit="79116bd0f9a103c633d888603ad27890e929dbdc"
LABEL org.opencontainers.image.concat-project-schema="1,2"
LABEL org.opencontainers.image.concat-renderer="cuda-hybrid-v1"

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates python3 python3-venv ffmpeg \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /worker/jobs /worker/outputs /worker/state /worker/.config /worker/.local/share \
    && chown -R 10001:10001 /worker

COPY --from=motion-generator /src/target/release/concat-motion-expand /usr/local/bin/concat-motion-expand
COPY --from=motion-generator /src/target/release/concat-title-raster /usr/local/bin/concat-title-raster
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
# Preseed the desktop's default small ASR model; other explicitly selected
# sizes may still download into this writable cache when requested.
RUN /opt/venv/bin/python -c "from faster_whisper import download_model; download_model('small', cache_dir='/worker/asr-models')" \
    && chown -R 10001:10001 /worker/asr-models
ENV CONCAT_ASR_MODEL_CACHE=/worker/asr-models
ENV PATH=/opt/venv/bin:$PATH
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
    && ffmpeg -hide_banner -encoders 2>/dev/null | grep -q h264_nvenc \
    && command -v ffprobe \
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

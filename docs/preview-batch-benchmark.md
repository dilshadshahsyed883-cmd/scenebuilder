# Batch preview benchmark protocol

This is the repeatable capture procedure for issue 257. It deliberately contains no fabricated timing results. Run the same workload before and after the implementation on the same machine, project, media, and renderer configuration before claiming a speedup.

## Fixed workload

- Open one representative project with a 1920x1080, 30 fps active timeline.
- Use the same 16 strictly increasing timestamps for every run: 0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30 seconds.
- Set maxSide to 480, batchLimit to 16, and concurrency to 2.
- Capture one cold run after restarting the application, then repeat the identical request without editing.
- Make one real timeline edit and repeat. The edited run must not reuse frames from the previous project revision.
- Repeat with concurrency set to 1 to quantify whether parallel source loading helps on the target machine.

## Measurements

Record the job's metrics object and wall-clock duration for each run.

| Measurement | Meaning |
| --- | --- |
| flattenMs | Timeline flattening performed once for the batch |
| titlePreparationMs | Title/caption preparation for the sampled time range |
| rendererStartupMs / rendererWasWarm | One-time preview renderer startup, reported separately |
| planBuildMs / planCacheHits / planCacheMisses | Timeline render-plan construction and reuse |
| mediaDecodeMs | Source loading and media decoding |
| compositeMs | Pixel composition |
| pngEncodeMs | PNG encoding |
| cacheHits / cacheMisses | Final frame-cache reuse |
| activeWorkersPeak / concurrency | Observed and requested worker bounds |
| firstFrameMs | Time from job start to the first completed frame (cold first-frame latency) |
| elapsedMs | Per-frame time, including cache lookup or rendering/encoding |
| jobResultBytes / jobResultBytesPeak | Current and peak inline result memory for one job |
| cacheBytes / cacheBytesPeak | Current and peak shared frame-cache memory |
| retainedJobs / maxRetainedJobs | Retained job count and configured cap |
| totalElapsedMs | End-to-end job duration |

## Results capture

| Run | Revision | Concurrency | Cache state | Wall time | Flatten ms | Renderer startup ms | Media decode ms | Composite ms | Cache hits |
| --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline sequential | unchanged | 1 | cold | Not measured | — | — | — | — | — |
| Batch first run | unchanged | 2 | cold | Not measured | — | — | — | — | — |
| Batch repeat | unchanged | 2 | warm | Not measured | — | — | — | — | — |
| Batch after edit | new revision | 2 | invalidated | Not measured | — | — | — | — | — |
| Batch single worker | unchanged | 1 | warm | Not measured | — | — | — | — | — |

Retention is bounded to eight jobs per manager for 30 minutes; the shared PNG cache is capped at 64 MiB and expires entries after five minutes. A single job's inline result budget is 16 MiB.

Do not close the issue or report a performance percentage until these values have been captured from the same fixture and machine. The code instrumentation is present; the measurements remain a verification task.

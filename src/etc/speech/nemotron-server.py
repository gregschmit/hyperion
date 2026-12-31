# A small server for NVIDIA's Nemotron Speech Streaming model, which vLLM can't serve: it is no
# LLM. It answers the call that vLLM answers, so m8r needs no change when you change the model
# (see /etc/containers/systemd/stt.container): POST /v1/audio/transcriptions with the recording in
# the form field "file" gives {"text": "..."}. It gives a whole recording's text at once.
import io
import os
import threading

import av
import numpy as np
import torch
import uvicorn
from fastapi import FastAPI, File, UploadFile
from transformers import AutoModelForRNNT, AutoProcessor

MODEL = os.environ.get("MODEL", "nvidia/nemotron-speech-streaming-en-0.6b")
REVISION = os.environ.get("REVISION") or None

processor = AutoProcessor.from_pretrained(MODEL, revision=REVISION)
model = AutoModelForRNNT.from_pretrained(MODEL, revision=REVISION, device_map="auto")
rate = processor.feature_extractor.sampling_rate
# One recording at a time on the GPU: FastAPI runs each request in a thread of its own.
gpu = threading.Lock()
app = FastAPI()


def decode(recording: bytes) -> np.ndarray:
    """Make mono samples at the model's rate from any format a browser records (WebM, MP4, WAV)."""
    resampler = av.AudioResampler(format="flt", layout="mono", rate=rate)
    with av.open(io.BytesIO(recording)) as container:
        frames = [out for frame in container.decode(audio=0) for out in resampler.resample(frame)]
        frames += resampler.resample(None)
    return np.concatenate([frame.to_ndarray()[0] for frame in frames])


@app.get("/health")
def health():
    return {"status": "ok"}


@app.post("/v1/audio/transcriptions")
def transcribe(file: UploadFile = File(...)):
    audio = decode(file.file.read())
    with gpu, torch.inference_mode():
        inputs = processor(audio, sampling_rate=rate)
        inputs.to(model.device, dtype=model.dtype)
        output = model.generate(**inputs, return_dict_in_generate=True)
    return {"text": processor.decode(output.sequences, skip_special_tokens=True)[0]}


uvicorn.run(app, host="0.0.0.0", port=8000)

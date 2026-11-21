#!/usr/bin/env python3
"""Luno's persistent yt-dlp worker.

One long-lived process per app session. The bundled yt-dlp is a PyInstaller
one-file build that spends seconds unpacking and re-validating its Python
runtime on every launch; running yt-dlp as a library here pays that cost once.

Protocol: newline-delimited JSON.

  parent -> worker
    {"id":"<job>","op":"search","query":"artist title","prefix":"ytsearch","limit":8}
    {"id":"<job>","op":"download","url":"https://...","destination":"/abs/tmp.mp4",
     "ladder":"...","ffmpeg_dir":"/path/to/bin"}
    {"id":"<job>","op":"cancel"}
    {"op":"ping"} | {"op":"shutdown"}

  worker -> parent
    {"op":"ready","version":"<yt-dlp version>","python":"3.x"}
    {"id":"<job>","event":"plan","streams":[{"format_id":"...","total":123|null}]}
    {"id":"<job>","event":"progress","video_id":"...","format_id":"...",
     "vcodec":"...","acodec":"...","downloaded":123,"total":456|null}
    {"id":"<job>","event":"done","results":[...] | "path":"/abs/file"}
    {"id":"<job>","event":"cancelled"} | {"id":"<job>","event":"error","message":"..."}

stdout carries protocol lines only: before the loop starts, Python's stdout is
redirected to stderr so yt-dlp and any library output cannot corrupt the
stream. `--version` prints the embedded yt-dlp version for release verification.
"""
from __future__ import annotations

import json
import os
import queue
import signal
import sys
import threading
import time

import yt_dlp

VERSION = yt_dlp.version.__version__


class Cancelled(Exception):
    """Raised from a download progress hook when the parent cancels the job."""


class Worker:
    def __init__(self, protocol_out):
        self.protocol = protocol_out
        self.write_lock = threading.Lock()
        self.jobs: "queue.Queue[dict]" = queue.Queue()
        self.cancelled: dict[str, threading.Event] = {}
        self.thread = threading.Thread(target=self._run, name="ytdlp-jobs", daemon=True)

    # -- protocol ---------------------------------------------------------
    def emit(self, payload: dict) -> None:
        line = json.dumps(payload, separators=(",", ":"), ensure_ascii=False)
        with self.write_lock:
            try:
                self.protocol.write(line + "\n")
                self.protocol.flush()
            except (BrokenPipeError, OSError):
                os._exit(0)

    def start(self) -> None:
        self.emit({"op": "ready", "version": VERSION, "python": sys.version.split()[0]})
        self.thread.start()

    def submit(self, request: dict) -> None:
        job_id = str(request.get("id") or "")
        if not job_id:
            return
        if request.get("op") == "cancel":
            self.cancel(job_id)
            return
        self.cancelled[job_id] = threading.Event()
        self.jobs.put(request)

    def cancel(self, job_id: str) -> None:
        event = self.cancelled.get(job_id)
        if event is not None:
            event.set()

    # -- job loop ---------------------------------------------------------
    def _run(self) -> None:
        while True:
            request = self.jobs.get()
            if request is None:
                return
            job_id = request["id"]
            cancel = self.cancelled.get(job_id) or threading.Event()
            try:
                operation = request.get("op")
                if operation == "search":
                    self._search(request, cancel)
                elif operation == "download":
                    self._download(request, cancel)
                else:
                    self.emit({"id": job_id, "event": "error", "message": f"unknown op: {operation}"})
            except Cancelled:
                self.emit({"id": job_id, "event": "cancelled"})
            except Exception as error:  # noqa: BLE001 - protocol boundary
                message = str(error).strip().splitlines()
                self.emit({"id": job_id, "event": "error", "message": (message[0] if message else "download failed")[:500]})
            finally:
                self.cancelled.pop(job_id, None)
                self.jobs.task_done()

    # -- operations -------------------------------------------------------
    def _search(self, request: dict, cancel: threading.Event) -> None:
        if cancel.is_set():
            raise Cancelled()
        query = str(request.get("query") or "").strip()
        if not query:
            raise RuntimeError("empty search query")
        prefix = str(request.get("prefix") or "ytsearch")
        limit = max(1, min(int(request.get("limit") or 8), 32))
        options = {
            "quiet": True,
            "no_warnings": True,
            "socket_timeout": 15,
            "extract_flat": True,
            "skip_download": True,
            "playlist_items": f"1:{limit}",
        }
        with yt_dlp.YoutubeDL(options) as ydl:
            info = ydl.extract_info(f"{prefix}{limit}:{query}", download=False)
        if cancel.is_set():
            raise Cancelled()
        entries = (info or {}).get("entries") or []
        results = []
        for entry in entries:
            if not entry or not entry.get("id"):
                continue
            video_id = str(entry["id"])
            results.append({
                "id": video_id,
                "title": entry.get("title") or video_id,
                "artist": entry.get("uploader"),
                "url": entry.get("webpage_url") or f"https://www.youtube.com/watch?v={video_id}",
            })
        self.emit({"id": request["id"], "event": "done", "results": results})

    def _download(self, request: dict, cancel: threading.Event) -> None:
        if cancel.is_set():
            raise Cancelled()
        url = str(request.get("url") or "")
        destination = str(request.get("destination") or "")
        if not url or not destination:
            raise RuntimeError("download needs url and destination")
        ladder = str(request.get("ladder") or "bv*+ba/b")
        ffmpeg_dir = request.get("ffmpeg_dir")
        progress_enabled = bool(request.get("progress", True))
        job_id = request["id"]
        state = {"last_progress": 0.0, "planned": set()}

        def hook(status: dict) -> None:
            if cancel.is_set():
                raise Cancelled()
            if not progress_enabled:
                return
            info = status.get("info_dict") or {}
            # Emit a plan entry for every selected stream as it appears. The
            # video and audio halves of an explicit bv+ba ladder surface on
            # different hook calls, and the parent needs both totals for a
            # truthful combined percentage.
            candidates = [
                (fmt.get("format_id"), fmt.get("filesize") or fmt.get("filesize_approx"))
                for fmt in info.get("requested_formats") or []
            ]
            if info.get("format_id"):
                candidates.append((info.get("format_id"), info.get("filesize") or info.get("filesize_approx")))
            fresh = []
            for format_id, total in candidates:
                key = str(format_id or "")
                if key and key not in state["planned"]:
                    state["planned"].add(key)
                    fresh.append({"format_id": key, "total": total})
            if fresh:
                self.emit({"id": job_id, "event": "plan", "streams": fresh})
            if status.get("status") != "downloading":
                return
            now = time.monotonic()
            if now - state["last_progress"] < 0.05:
                return
            state["last_progress"] = now
            self.emit({
                "id": job_id,
                "event": "progress",
                "video_id": info.get("id"),
                "format_id": info.get("format_id"),
                "vcodec": info.get("vcodec"),
                "acodec": info.get("acodec"),
                "downloaded": int(status.get("downloaded_bytes") or 0),
                "total": status.get("total_bytes") or status.get("total_bytes_estimate"),
            })

        options = {
            "quiet": True,
            "no_warnings": True,
            "socket_timeout": 15,
            "noprogress": True,
            "noplaylist": True,
            "overwrites": True,
            "format": ladder,
            "outtmpl": destination,
            "merge_output_format": "mp4",
            "concurrent_fragment_downloads": 8,
            "progress_hooks": [hook],
        }
        if ffmpeg_dir:
            options["ffmpeg_location"] = str(ffmpeg_dir)
        try:
            with yt_dlp.YoutubeDL(options) as ydl:
                ydl.extract_info(url, download=True)
        except Exception:
            self._remove_partial(destination)
            raise
        if cancel.is_set():
            self._remove_partial(destination)
            raise Cancelled()
        produced = destination if os.path.isfile(destination) else self._locate(destination)
        if produced is None:
            raise RuntimeError("downloader produced no file")
        if produced != destination:
            os.replace(produced, destination)
        self.emit({"id": job_id, "event": "done", "path": destination})

    @staticmethod
    def _locate(destination: str):
        directory = os.path.dirname(destination) or "."
        base = os.path.basename(destination)
        try:
            for name in sorted(os.listdir(directory)):
                if name.startswith(base) and not name.endswith((".part", ".ytdl")):
                    return os.path.join(directory, name)
        except OSError:
            return None
        return None

    @staticmethod
    def _remove_partial(destination: str) -> None:
        for suffix in ("", ".part", ".ytdl"):
            try:
                os.remove(destination + suffix)
            except OSError:
                pass


def main() -> int:
    if any(argument in ("--version", "-v", "--yt-dlp-version") for argument in sys.argv[1:]):
        print(VERSION)
        return 0
    protocol_out = sys.stdout
    # Keep stdout exclusively for the protocol: everything else (yt-dlp
    # warnings, print() from libraries) goes to stderr.
    sys.stdout = sys.stderr
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    worker = Worker(protocol_out)
    worker.start()
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            request = json.loads(line)
        except json.JSONDecodeError:
            continue
        operation = request.get("op")
        if operation == "shutdown":
            return 0
        if operation == "ping":
            worker.emit({"op": "pong", "version": VERSION})
            continue
        worker.submit(request)
    # stdin closed: let queued jobs finish so a one-shot client (`echo ... |
    # worker`) still receives its result, then exit.
    worker.jobs.join()
    return 0


if __name__ == "__main__":
    sys.exit(main())

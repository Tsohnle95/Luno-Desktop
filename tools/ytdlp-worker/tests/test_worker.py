"""Offline tests for the persistent yt-dlp worker protocol.

No network: `yt_dlp.YoutubeDL` is replaced with fakes. Run with:
    python -m unittest discover -s tools/ytdlp-worker/tests -q
"""
import json
import os
import queue
import sys
import tempfile
import threading
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import worker  # noqa: E402


class Capture:
    def __init__(self):
        self.lines = []
        self.lock = threading.Lock()

    def write(self, text):
        with self.lock:
            self.lines.append(text)

    def flush(self):
        pass

    def events(self):
        with self.lock:
            return [json.loads(line) for line in self.lines if line.strip()]


class WorkerTestCase(unittest.TestCase):
    def setUp(self):
        self.capture = Capture()
        self.worker = worker.Worker(self.capture)
        self.worker_started = True
        self.worker.thread.start()

    def tearDown(self):
        self.worker.jobs.put(None)
        self.worker.thread.join(timeout=2)
        self.assertFalse(self.worker.thread.is_alive(), "job thread must stop")

    def wait_done(self):
        self.worker.jobs.join()
        return self.capture.events()


class SearchTests(WorkerTestCase):
    def test_search_maps_results_and_keeps_stdout_clean(self):
        class FakeYDL:
            def __init__(self, options):
                self.options = options

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def extract_info(self, url, download=False):
                self.url = url
                return {"entries": [
                    {"id": "abc123", "title": "Song official video", "uploader": "Artist", "webpage_url": "https://youtu.be/abc123"},
                    {"id": "def456", "title": "Another", "uploader": None},
                    None,
                ]}

        with mock.patch.object(worker.yt_dlp, "YoutubeDL", FakeYDL):
            self.worker.submit({"id": "s1", "op": "search", "query": "Artist Song", "limit": 8})
            events = self.wait_done()
        done = [event for event in events if event.get("id") == "s1" and event.get("event") == "done"]
        self.assertEqual(len(done), 1)
        results = done[0]["results"]
        self.assertEqual(results[0], {"id": "abc123", "title": "Song official video", "artist": "Artist", "url": "https://youtu.be/abc123"})
        self.assertEqual(results[1]["url"], "https://www.youtube.com/watch?v=def456")


class DownloadTests(WorkerTestCase):
    def _fake_ydl(self, destination, cancel_after=None, fail=False):
        class FakeYDL:
            def __init__(self, options):
                self.options = options

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def extract_info(self, url, download=False):
                if fail:
                    raise RuntimeError("extractor refused the video")
                hook = self.options["progress_hooks"][0]
                info = {
                    "id": "vid",
                    "format_id": "137",
                    "vcodec": "avc1.640028",
                    "acodec": "none",
                    "requested_formats": [
                        {"format_id": "137", "filesize": 600},
                        {"format_id": "140", "filesize": 400},
                    ],
                }
                hook({"status": "downloading", "info_dict": info, "downloaded_bytes": 100, "total_bytes": 600})
                hook({"status": "downloading", "info_dict": info, "downloaded_bytes": 700, "total_bytes": 600})
                with open(destination, "wb") as handle:
                    handle.write(b"synthetic mp4")
                return info

        return FakeYDL

    def test_download_reports_plan_progress_and_done(self):
        with tempfile.TemporaryDirectory() as directory:
            destination = os.path.join(directory, "out.mp4")
            with mock.patch.object(worker.yt_dlp, "YoutubeDL", self._fake_ydl(destination)):
                self.worker.submit({"id": "d1", "op": "download", "url": "https://youtu.be/vid", "destination": destination, "ladder": "bv*+ba/b"})
                events = self.wait_done()
            plan = next(event for event in events if event.get("id") == "d1" and event.get("event") == "plan")
            self.assertEqual([stream["format_id"] for stream in plan["streams"]], ["137", "140"])
            progress = [event for event in events if event.get("id") == "d1" and event.get("event") == "progress"]
            self.assertTrue(progress, "progress events must be emitted")
            self.assertEqual(progress[0]["downloaded"], 100)
            self.assertEqual(progress[0]["total"], 600)
            self.assertEqual(progress[0]["vcodec"], "avc1.640028")
            done = next(event for event in events if event.get("id") == "d1" and event.get("event") == "done")
            self.assertEqual(done["path"], destination)
            self.assertTrue(os.path.isfile(destination))

    def test_download_error_is_reported_and_partial_removed(self):
        with tempfile.TemporaryDirectory() as directory:
            destination = os.path.join(directory, "out.mp4")
            with mock.patch.object(worker.yt_dlp, "YoutubeDL", self._fake_ydl(destination, fail=True)):
                self.worker.submit({"id": "d2", "op": "download", "url": "https://youtu.be/vid", "destination": destination})
                events = self.wait_done()
            error = next(event for event in events if event.get("id") == "d2" and event.get("event") == "error")
            self.assertIn("refused", error["message"])

    def test_cancel_mid_download_reports_cancelled_and_cleans_up(self):
        with tempfile.TemporaryDirectory() as directory:
            destination = os.path.join(directory, "out.mp4")

            worker_ref = self.worker

            class CancellingYDL:
                def __init__(self, options):
                    self.options = options

                def __enter__(self):
                    return self

                def __exit__(self, *args):
                    return False

                def extract_info(self, url, download=False):
                    hook = self.options["progress_hooks"][0]
                    info = {"id": "vid", "format_id": "137", "vcodec": "avc1", "acodec": "none"}
                    # The parent cancels while the transfer is in flight.
                    worker_ref.cancel("d3")
                    hook({"status": "downloading", "info_dict": info, "downloaded_bytes": 10, "total_bytes": 100})
                    return info

            with mock.patch.object(worker.yt_dlp, "YoutubeDL", CancellingYDL):
                self.worker.submit({"id": "d3", "op": "download", "url": "https://youtu.be/vid", "destination": destination})
                events = self.wait_done()
            cancelled = [event for event in events if event.get("id") == "d3" and event.get("event") == "cancelled"]
            self.assertEqual(len(cancelled), 1, events)
            self.assertFalse(os.path.exists(destination))


class ProtocolTests(unittest.TestCase):
    def test_version_and_ping_round_trip_in_a_real_process(self):
        import subprocess
        script = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "worker.py")
        version = subprocess.run([sys.executable, script, "--version"], capture_output=True, text=True, timeout=120)
        self.assertEqual(version.returncode, 0, version.stderr)
        self.assertEqual(version.stdout.strip(), worker.VERSION)
        process = subprocess.Popen([sys.executable, script], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        try:
            ready = json.loads(process.stdout.readline())
            self.assertEqual(ready["op"], "ready")
            self.assertEqual(ready["version"], worker.VERSION)
            process.stdin.write(json.dumps({"op": "ping"}) + "\n")
            process.stdin.flush()
            pong = json.loads(process.stdout.readline())
            self.assertEqual(pong["op"], "pong")
            process.stdin.write(json.dumps({"op": "shutdown"}) + "\n")
            process.stdin.flush()
            self.assertEqual(process.wait(timeout=60), 0)
        finally:
            if process.poll() is None:
                process.kill()


if __name__ == "__main__":
    unittest.main()

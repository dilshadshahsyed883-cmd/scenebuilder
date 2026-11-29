import hashlib
import io
import json
import subprocess
import unittest
from gpu_manifest_preflight import MAX_BYTES, preflight, pinned_image_preflight


class PreflightTests(unittest.TestCase):
    def test_receipt_and_canonical_hash(self):
        seen = []
        result = preflight(io.BytesIO(b'{"b":2,"a":1}'), seen.append)
        reordered = preflight(io.BytesIO(b'{"a":1,"b":2}'), seen.append)
        self.assertEqual(result['manifestSha256'], reordered['manifestSha256'])
        self.assertEqual(result['inputSha256'], hashlib.sha256(b'{"b":2,"a":1}').hexdigest())
        self.assertNotEqual(result['inputSha256'], reordered['inputSha256'])
        self.assertEqual(seen, [{'a': 1, 'b': 2}] * 2)
        self.assertTrue(result['manifestAccepted'])
        self.assertFalse(result['imageDigestVerified'])
        self.assertFalse(result['renderVerified'])

    def test_invalid_input(self):
        for data in (b'[]', b'bad json', b'{"x":NaN}', b' ' * (MAX_BYTES + 1)):
            with self.subTest(data=data[:40]):
                with self.assertRaises(ValueError):
                    preflight(io.BytesIO(data), lambda _: self.fail('validator called'))

    def test_duplicate_keys_rejected_before_planning(self):
        for data in (b'{"x":1,"x":2}', b'{"x":[{"y":1,"y":2}]}'):
            with self.subTest(data=data):
                with self.assertRaisesRegex(ValueError, "Duplicate JSON object key"):
                    preflight(io.BytesIO(data), lambda _: self.fail("validator called"))

    def test_worker_rejection_propagates(self):
        def reject(_):
            raise ValueError('Unsupported feature')
        with self.assertRaisesRegex(ValueError, 'Unsupported feature'):
            preflight(io.BytesIO(b'{}'), reject)


class PinnedImageTests(unittest.TestCase):
    image = "ghcr.io/example/concat@sha256:" + "a" * 64
    image_id = "sha256:" + "b" * 64

    def runner(self, *, wrong_digest=False, wrong_receipt=False, refusal=False):
        calls = []
        def run(args, **kwargs):
            calls.append((args, kwargs))
            if args[1:3] == ["image", "inspect"]:
                value = [{"Id": self.image_id, "RepoDigests": [
                    self.image if not wrong_digest else self.image.replace("a" * 64, "c" * 64)
                ]}]
                return subprocess.CompletedProcess(args, 0, json.dumps(value).encode(), b"")
            receipt = preflight(io.BytesIO(kwargs["input"]), lambda _: None)
            if wrong_receipt:
                receipt["inputSha256"] = "0" * 64
            return subprocess.CompletedProcess(args, int(refusal), json.dumps(receipt).encode(), b"")
        return run, calls

    def test_pinned_digest_and_exact_bytes(self):
        run, calls = self.runner()
        result = pinned_image_preflight(io.BytesIO(b'{"x":1}'), self.image, runner=run, script="test")
        self.assertTrue(result["imageDigestVerified"])
        self.assertFalse(result["deployedWorkerVerified"])
        self.assertFalse(result["renderVerified"])
        self.assertIn(self.image_id, calls[1][0])
        self.assertIn("--pull=never", calls[1][0])
        self.assertIn("--network=none", calls[1][0])
        self.assertEqual(calls[1][1]["input"], b'{"x":1}')

    def test_unpinned_ref_wrong_digest_receipt_and_refusal(self):
        run, calls = self.runner()
        with self.assertRaises(ValueError):
            pinned_image_preflight(io.BytesIO(b"{}"), "concat:latest", runner=run)
        self.assertEqual(calls, [])
        for flags in ({"wrong_digest": True}, {"wrong_receipt": True}, {"refusal": True}):
            run, calls = self.runner(**flags)
            with self.assertRaises(ValueError):
                pinned_image_preflight(io.BytesIO(b"{}"), self.image, runner=run, script="test")
            if flags.get("wrong_digest"):
                self.assertEqual(len(calls), 1)


if __name__ == '__main__':
    unittest.main()

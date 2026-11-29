import hashlib
import io
import unittest
from gpu_manifest_preflight import MAX_BYTES, preflight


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


if __name__ == '__main__':
    unittest.main()

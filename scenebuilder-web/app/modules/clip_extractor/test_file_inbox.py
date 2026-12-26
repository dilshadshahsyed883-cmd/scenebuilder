import os, tempfile, time, unittest
from unittest import mock
from app.modules.clip_extractor import file_inbox

class FileInboxTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.patch = mock.patch.object(file_inbox, "data_root",
                                       lambda: __import__("pathlib").Path(self.tmp.name))
        self.patch.start()
    def tearDown(self):
        self.patch.stop(); self.tmp.cleanup()
    def test_roundtrip_signed_and_owner_scope(self):
        meta = file_inbox.save("alice", "../../evil.zip", b"zip-bytes")
        self.assertEqual(meta["filename"], "evil.zip")
        self.assertEqual(file_inbox.get(meta["id"])["size"], 9)
        path = meta["download_path"]
        exp = path.split("exp=")[1].split("&")[0]; sig = path.split("sig=")[1]
        self.assertTrue(file_inbox.verify_signed(meta["id"], exp, sig))
        self.assertFalse(file_inbox.verify_signed(meta["id"], exp, "0"*64))
        self.assertFalse(file_inbox.verify_signed(meta["id"], "1", sig))
        self.assertEqual(len(file_inbox.list_files("alice")), 1)
        self.assertEqual(file_inbox.list_files("bob"), [])
        self.assertFalse(file_inbox.delete("bob", meta["id"]))
        self.assertTrue(file_inbox.delete("alice", meta["id"]))
        self.assertIsNone(file_inbox.get(meta["id"]))
    def test_expiry_cleanup_and_traversal_id(self):
        meta = file_inbox.save("alice", "a.zip", b"x")
        self.assertEqual(file_inbox.cleanup(now=time.time() + file_inbox.TTL_SECONDS + 1), 1)
        self.assertIsNone(file_inbox.get("../../etc/passwd"))
    def test_size_cap(self):
        with mock.patch.object(file_inbox, "MAX_BYTES", 3):
            with self.assertRaises(ValueError):
                file_inbox.save("alice", "a.zip", b"1234")
if __name__ == "__main__":
    unittest.main()

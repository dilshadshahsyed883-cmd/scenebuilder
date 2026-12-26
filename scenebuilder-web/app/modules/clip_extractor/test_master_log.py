import tempfile, unittest
from pathlib import Path
from unittest import mock
from app.modules.clip_extractor import master_log

class MasterLogTests(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        self.patch=mock.patch.object(master_log,"data_root",lambda:Path(self.tmp.name))
        self.patch.start()
    def tearDown(self): self.patch.stop(); self.tmp.cleanup()
    def test_write_read_filter_owner_secret_scrub(self):
        master_log.log_event("clip","error","S1C1 failed ce_abcdefgh12345678 Bearer xyz","alice")
        master_log.log_event("sync-drive","info","added=1","bob")
        logs=master_log.read_logs("alice")
        self.assertEqual(len(logs),1)
        self.assertNotIn("ce_abcdefgh",logs[0]["message"])
        self.assertNotIn("Bearer xyz",logs[0]["message"])
        self.assertIn("PKT",logs[0]["time_pkt"])
        self.assertEqual(len(master_log.read_logs("alice",source="sync-drive")),0)
        self.assertEqual(len(master_log.read_logs("",admin=True)),2)
        self.assertEqual(len(master_log.read_logs("bob",search="added")),1)
if __name__=="__main__": unittest.main()

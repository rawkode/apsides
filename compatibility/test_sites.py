"""A ready Deployment alone is insufficient evidence of a functioning Service."""
import unittest

from site_check import ready_pods


class ServiceEvidence(unittest.TestCase):
    def setUp(self):
        self.pods = [{"metadata": {"name": name, "uid": uid},
                      "status": {"conditions": [{"type": "Ready", "status": "True"}]}}
                     for name, uid in (("one", "a"), ("two", "b"))]
        self.slices = [{"endpoints": [{"targetRef": {"uid": uid}, "conditions": {"ready": True}}]}
                       for uid in ("a", "b")]

    def test_only_the_current_replicas_can_serve(self):
        self.assertEqual(ready_pods(self.pods, self.slices, 2), {"a": "one", "b": "two"})
        self.assertIsNone(ready_pods(self.pods, self.slices, 3))
        self.slices[0]["endpoints"][0]["targetRef"]["uid"] = "old"
        self.assertIsNone(ready_pods(self.pods, self.slices, 2))

    def test_unready_or_terminating_endpoints_do_not_count(self):
        endpoint = self.slices[0]["endpoints"][0]
        for conditions in ({"ready": False}, {}, {"ready": True, "terminating": True}):
            endpoint["conditions"] = conditions
            self.assertIsNone(ready_pods(self.pods, self.slices, 2))

    def test_ready_endpoint_cannot_mask_an_unready_pod(self):
        self.pods[1]["status"]["conditions"][0]["status"] = "False"
        self.assertIsNone(ready_pods(self.pods, self.slices, 2))


if __name__ == "__main__":
    unittest.main()

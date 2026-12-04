"""Compare the two declared decision routes without making a network request."""
import os
from pathlib import Path
import re
import subprocess
import unittest


ROOT = Path(__file__).resolve().parents[2]
PARTNER_REVISION = "c4c4d2a7560d31768da08d8ad9335f4f08667344"


class DecisionRoute(unittest.TestCase):
    @unittest.skipUnless(
        os.environ.get("AI_GUARD_REPOSITORY"),
        "requiert AI_GUARD_REPOSITORY (gate EXT-GUARD)",
    )
    def test_adapter_targets_a_native_decision_route(self):
        partner = subprocess.check_output(
            ["git", "--no-optional-locks", "-C", os.environ["AI_GUARD_REPOSITORY"],
             "show", f"{PARTNER_REVISION}:src/api.rs"], text=True, timeout=30,
        )
        router = partner.split("pub fn gateway_router", 1)[1].split("async fn ingest", 1)[0]
        leaves = re.findall(r'\.route\("([^"]+)",\s*post\(decide\)\)', router)
        prefixes = re.findall(r'\.nest\("([^"]+)",\s*routes', router)
        self.assertTrue(leaves and prefixes, "could not identify the partner decision routes")
        partner_routes = {prefix + leaf for prefix in prefixes for leaf in leaves}
        source = (ROOT / "crates/unleash-guard-adapter/src/adapter.rs").read_text()
        evaluate = source.split("pub async fn evaluate_wire", 1)[1].split("pub async fn", 1)[0]
        leaf = re.search(r'endpoint_url\("([^"]+)"\)', evaluate)
        endpoint = source.split("fn endpoint_url(", 1)[1].split("Ok(url)", 1)[0]
        version = re.search(r'segments.push\("([^"]+)"\)', endpoint)
        self.assertIsNotNone(leaf, "could not identify the adapter decision leaf")
        self.assertIsNotNone(version, "could not identify the adapter route prefix")
        self.assertIn(f"/{version[1]}/{leaf[1]}", partner_routes)


if __name__ == "__main__":
    unittest.main()

"""Check the nominal broker evidence against the effect classes in its witness."""
import json
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[2]


class BrokerEvidenceScope(unittest.TestCase):
    def test_nominal_effect_classes_match_report(self):
        record = json.loads((ROOT / "qualification/evidence/EV-F017-002.json").read_text())
        witness = (ROOT / record["artifacts"][0]).read_text()
        cases = witness.split("let cases = [", 1)[1].split("];", 1)[0]
        exercised = set(re.findall(r"EffectsClass::(\w+)", cases))
        self.assertTrue(exercised, "the named witness must exercise some effect classes")
        claim = " ".join(record["clauses_verified"])
        if "every closed effect class" in claim.lower():
            source = (ROOT / "crates/unleash-action-broker/src/effects.rs").read_text()
            enumeration = source.split("pub const ALL:", 1)[1].split("= [", 1)[1].split("];", 1)[0]
            claimed = set(re.findall(r"Self::(\w+)", enumeration))
        else:
            claimed = set(re.findall(r"EffectsClass::(\w+)", claim))
        self.assertSetEqual(exercised, claimed)


if __name__ == "__main__":
    unittest.main()

import socket
import struct
import unittest

from weaknet_lab import (
    ANOMALY_SCENARIOS,
    WAN_MATRIX,
    burst_loss_command,
    conntrack_flush_message,
    netem_command,
    nft_snat_rules,
    reorder_command,
)


class WeaknetLabTests(unittest.TestCase):
    def test_six_tiers_and_six_anomalies_are_defined(self):
        self.assertEqual(len(WAN_MATRIX), 6)
        self.assertEqual(
            [row[0] for row in WAN_MATRIX],
            [
                "lan-1ms-0pct-1g",
                "cn-bb-20ms-0.1pct-500m",
                "asia-60ms-0.5pct-200m",
                "us-eu-180ms-1pct-100m",
                "mobile-80ms-3pct-50m",
                "poor-300ms-5pct-10m",
            ],
        )
        self.assertEqual(
            ANOMALY_SCENARIOS,
            (
                "reorder",
                "burst-loss",
                "bw-drop-recover",
                "blackout-3s",
                "ip-roaming",
                "nat-remap",
            ),
        )

    def test_netem_reorder_and_burst_loss_commands(self):
        netem = netem_command("uplink", 180.0, 10.0, 1.0, 100)
        self.assertIn("90.00ms", netem)
        self.assertIn("5.00ms", netem)
        self.assertIn("0.500%", netem)
        self.assertIn("100mbit", netem)

        reorder = reorder_command("uplink", 50.0, 10.0, 25.0, 50.0, 100)
        self.assertIn("reorder", reorder)
        self.assertIn("25.0%", reorder)
        self.assertIn("50.0%", reorder)

        burst = burst_loss_command("host91", 60.0, 10.0, 1.5, 25.0, 70.0, 0.1, 100)
        self.assertIn("gemodel", burst)
        self.assertIn("1.50%", burst)
        self.assertIn("70.00%", burst)

    def test_nft_snat_rules_and_conntrack_flush_message(self):
        initial = nft_snat_rules("uplink", "192.168.91.2", 20000, 24999)
        self.assertIn("192.168.91.2:20000-24999", initial)
        self.assertNotIn("drop", initial)

        remapped = nft_snat_rules(
            "uplink", "192.168.91.2", 25000, 29999, drop_old_range=(20000, 24999)
        )
        self.assertIn("192.168.91.2:25000-29999", remapped)
        self.assertIn("udp dport 20000-24999 drop", remapped)
        self.assertIn("tcp dport 20000-24999 drop", remapped)

        msg = conntrack_flush_message(socket.AF_INET)
        self.assertEqual(len(msg), 20)
        nl_len, nl_type, nl_flags, nl_seq, nl_pid, family, version, res_id = struct.unpack(
            "=IHHIIBBH", msg
        )
        self.assertEqual(nl_len, 20)
        self.assertEqual(nl_type, (1 << 8) | 2)
        self.assertEqual(nl_flags, 5)
        self.assertEqual(family, socket.AF_INET)


if __name__ == "__main__":
    unittest.main()

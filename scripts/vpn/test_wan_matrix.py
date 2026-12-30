import unittest

from wan_matrix import WAN_MATRIX, netem_command


class WanMatrixTests(unittest.TestCase):
    def test_six_required_wan_tiers_are_defined(self):
        labels = [row[0] for row in WAN_MATRIX]
        self.assertEqual(
            labels,
            [
                "1ms-0pct-1g",
                "20ms-0.1pct-500m",
                "60ms-0.5pct-200m",
                "180ms-1pct-100m",
                "80ms-3pct-50m",
                "300ms-5pct-10m",
            ],
        )

    def test_netem_command_splits_delay_jitter_and_loss_per_direction(self):
        cmd = netem_command("uplink", 60.0, 5.0, 0.5, 200)
        self.assertIn("30.00ms", cmd)
        self.assertIn("2.50ms", cmd)
        self.assertIn("0.250%", cmd)
        self.assertIn("200mbit", cmd)

        clean = netem_command("host91", 1.0, 0.2, 0.0, 1000)
        self.assertNotIn("loss", clean)
        self.assertIn("1000mbit", clean)


if __name__ == "__main__":
    unittest.main()

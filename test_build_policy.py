import unittest
from build_policy import Limits, classify, tune
from manager import load_config


class Policy(unittest.TestCase):
    def test_limits(self):
        self.assertEqual(load_config("config.example.json").build_limits, Limits())
        for data in (None, {"bad": 1}, {"slots": True}, {"mode": "on"}, {"go_procs": 0}):
            with self.assertRaises(ValueError):
                Limits.parse(data)

    def test_commands(self):
        for line in ("cargo +stable b", "cargo clippy", "go -C pkg test", "golangci-lint run",
                     "npm --prefix dir run build", "pnpm -C pkg test", "npm ci", "pnpm lint"):
            tool, *args = line.split()
            self.assertTrue(classify(tool, args), line)
        for line in ("npx -y server", "cargo fmt", "cargo run", "npm run dev",
                     "npm test -- --watch", "pnpm --unknown build", "go -- test",
                     "npm run -- build", "cargo metadata"):
            tool, *args = line.split()
            self.assertIsNone(classify(tool, args), line)

    def test_env(self):
        env = {"GOMAXPROCS": "1"}
        tune("go", env, Limits())
        tune("cargo", env, Limits())
        self.assertEqual(env, {"GOMAXPROCS": "1", "CARGO_BUILD_JOBS": "4", "RUST_TEST_THREADS": "4"})

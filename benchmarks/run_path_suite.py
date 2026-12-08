"""Historical experiment entry point; no benchmarks run here."""
import argparse


def main():
    message = 'The historical CONNECT/POST CLI and per-role CLI tuning experiment has been retired. Historical measurements remain unchanged. To reproduce them, use the matching frozen source snapshot and its benchmark driver. For current measurements, use run_unified_suite.py /absolute/path/to/nginx UNIQUE_PREFIX.'
    parser = argparse.ArgumentParser(description=message)
    parser.parse_known_args()
    parser.exit(2, message + "\n")


if __name__ == "__main__":
    main()

"""Historical experiment entry point; no benchmarks run here."""
import argparse


def main():
    message = 'The historical pre-cache/post-cache comparison with fixed attempt-count expectations has been retired. Historical measurements remain unchanged. To reproduce them, use the matching frozen source snapshot and its benchmark driver. For current measurements, use the current examples/probe_burst executable directly.'
    parser = argparse.ArgumentParser(description=message)
    parser.parse_known_args()
    parser.exit(2, message + "\n")


if __name__ == "__main__":
    main()

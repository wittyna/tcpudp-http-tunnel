"""Historical experiment entry point; no benchmarks run here."""
import argparse


def main():
    message = 'The fixed historical UDP batching experiment has been retired. Historical measurements remain unchanged. To reproduce them, use the matching frozen source snapshot and its benchmark driver. For current measurements, use run_udp_comparison.py --before /path/to/yaml-baseline/tcpudp-http-tunnel --prefix UNIQUE_PREFIX.'
    parser = argparse.ArgumentParser(description=message)
    parser.parse_known_args()
    parser.exit(2, message + "\n")


if __name__ == "__main__":
    main()

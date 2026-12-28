"""Generate the offline direct list from APNIC delegated statistics on stdin."""
import ipaddress
import sys

nets = {4: [], 6: []}
for line in sys.stdin:
    parts = line.strip().split("|")
    if parts[:2] != ["apnic", "CN"] or parts[6] not in ("allocated", "assigned"):
        continue
    if parts[2] == "ipv4":
        ip = ipaddress.IPv4Address(parts[3])
        nets[4].extend(ipaddress.summarize_address_range(ip, ip + int(parts[4]) - 1))
    if parts[2] == "ipv6":
        nets[6].append(ipaddress.IPv6Network((parts[3], int(parts[4]))))
for version in (4, 6):
    assert len(nets[version]) > 1000
    for network in ipaddress.collapse_addresses(nets[version]):
        print(network)

# Rules the product must keep

Full list with reasons: "Invariants" in `docs/ARCHITECTURE.md`, and `SECURITY.md`.

1. Never take a phone away from a working macOS driver.
2. Remove only our own interfaces (`feth7070`/`feth7071`) and our own network service.
3. Never write an incomplete network service order.
4. Never run `adb` as root, or from a place other users can write to.
5. Only IPv4 and ARP cross the bridge.
6. Never report "online" without a routable address.
7. Data from the phone is untrusted: bounds-checked, no panics.
8. One running instance at a time.

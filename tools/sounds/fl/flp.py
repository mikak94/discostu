"""Minimal raw FLP / FST event reader-writer."""
import struct, sys


def read(path):
    b = open(path, "rb").read()
    assert b[:4] == b"FLhd", b[:4]
    hlen = struct.unpack("<I", b[4:8])[0]
    header = b[8:8 + hlen]
    p = 8 + hlen
    assert b[p:p + 4] == b"FLdt"
    dlen = struct.unpack("<I", b[p + 4:p + 8])[0]
    p += 8
    end = p + dlen
    evs = []
    while p < end:
        eid = b[p]; p += 1
        if eid == 172 and b[p + 3] == 192:
            # FL 25 saves 172 with 3 bytes, followed by a 192 "FL Studio <version>" text event
            v = b[p:p + 3]; p += 3
        elif eid < 64:
            v = b[p:p + 1]; p += 1
        elif eid < 128:
            v = b[p:p + 2]; p += 2
        elif eid < 192:
            v = b[p:p + 4]; p += 4
        else:
            n = 0; sh = 0
            while True:
                c = b[p]; p += 1
                n |= (c & 0x7F) << sh; sh += 7
                if not c & 0x80:
                    break
            v = b[p:p + n]; p += n
        evs.append([eid, v])
    return header, evs


def varint(n):
    out = bytearray()
    while True:
        c = n & 0x7F; n >>= 7
        if n:
            out.append(c | 0x80)
        else:
            out.append(c); return bytes(out)


def write(path, header, evs):
    body = bytearray()
    for eid, v in evs:
        body.append(eid)
        if eid >= 192:
            body += varint(len(v))
        body += v
    with open(path, "wb") as f:
        f.write(b"FLhd" + struct.pack("<I", len(header)) + header)
        f.write(b"FLdt" + struct.pack("<I", len(body)) + body)


def show(v, eid):
    if eid < 192:
        return str(int.from_bytes(v, "little"))
    if eid in (192, 193, 194, 196, 199, 201, 203, 204, 206, 231, 239, 241, 242):
        try:
            return "txt:" + v.decode("utf-16-le").rstrip("\0")[:80]
        except Exception:
            pass
    return f"[{len(v)}] {v[:24].hex()}"


if __name__ == "__main__":
    h, evs = read(sys.argv[1])
    print("header", h.hex())
    for i, (e, v) in enumerate(evs):
        print(i, e, show(v, e))

# Striped pictures: design note (2026-11-28)

**Why:** a whole picture is one fountain-coded transfer, so nothing shows until
enough packets arrive. Striped pictures send each horizontal band as its own
transfer, so bands that arrive can be shown.

**Rulings**
- Band height 16 rows. Pictures are padded at the bottom with black to a whole
  number of bands, so every band is exactly 16 rows high.
- Each band is an ordinary transfer with its own transfer id
  `(base + index) & 0xFF`. Its own WebP, fountain code and header.
  The base id is recovered as `(transfer_id - strip_index) & 0xFF`.
- No band carries a thumbnail (removed in stage 3 Task 1b; the receiving PC
  makes its gallery thumbnail from the decoded PNG). Originally band 0 carried one.
- Compact header gains two bytes: `strip_index`, `strip_count`.
  `strip_count` 0 means a whole picture, so old-style transfers still parse.
  Wire change: `COMPACT_LEN` 25 to 27.
- Receiver keeps bands per (from_call, base id). A band with a different count
  or width starts a new picture under that id. Bands that do not decode are
  rejected. Missing bands render black.
- `rx` writes `<stem>.png` (the picture so far), `<stem>_sNN.webp` for each band,
  and `<stem>.json` listing received and missing bands. It exits 2 while no
  picture is complete, even if bands were saved.

**Cost:** airtime rises. Each band carries its own WebP header, recovery packets
and frame headers. Measured: STANDARD 320x240 test picture 1.5 min whole vs
5.0 min striped; ROBUST MMSSTV Current 16.9 min whole vs 24.1 min striped.

**Not yet covered:** the live station (`send`/`connect`) still sends whole
pictures. Strips are only in the offline `tx` and `rx` commands.

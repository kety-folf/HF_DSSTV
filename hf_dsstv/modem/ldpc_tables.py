"""IEEE 802.11ad (DMG) LDPC base matrices, n = 672, Z = 42.

Each entry is the right-cyclic shift of a 42x42 identity sub-matrix
(row r of the block has its 1 in column (r + shift) mod 42); -1 is the
all-zero sub-matrix.

Source: IEEE Std 802.11ad-2012 Sec. 21.6.7.2 (802.11-2016 Sec. 20.6.3.2.3),
Tables for code rates 1/2 and 3/4.

Verification: every entry of both tables was cross-checked against the
expanded parity-check matrices published as alist files in the RPTU
Kaiserslautern-Landau channel codes database ("More LDPC codes", WiGig
802.11ad N=672):
  https://rptu.de/fileadmin/chaco/public/alists_11ad/wigig_R05_N672_K336.alist
  https://rptu.de/fileadmin/chaco/public/alists_11ad/wigig_R075_N672_K504.alist
For each block row, the alist row for the block's first check node lists
exactly the columns 42*j + shift[j] for the non-negative entries below
(row/column weight profiles also match: rate 1/2 rows 5..8, cols 4..1;
rate 3/4 rows 13..15).
"""

Z = 42

# Rate 1/2: 8 x 16 base matrix.
BASE_R1_2 = (
    (40, -1, 38, -1, 13, -1,  5, -1, 18, -1, -1, -1, -1, -1, -1, -1),
    (34, -1, 35, -1, 27, -1, -1, 30,  2,  1, -1, -1, -1, -1, -1, -1),
    (-1, 36, -1, 31, -1,  7, -1, 34, -1, 10, 41, -1, -1, -1, -1, -1),
    (-1, 27, -1, 18, -1, 12, 20, -1, -1, -1, 15,  6, -1, -1, -1, -1),
    (35, -1, 41, -1, 40, -1, 39, -1, 28, -1, -1,  3, 28, -1, -1, -1),
    (29, -1,  0, -1, -1, 22, -1,  4, -1, 28, -1, 27, -1, 23, -1, -1),
    (-1, 31, -1, 23, -1, 21, -1, 20, -1, -1, 12, -1, -1,  0, 13, -1),
    (-1, 22, -1, 34, 31, -1, 14, -1,  4, -1, -1, -1, 13, -1, 22, 24),
)

# Rate 3/4: 4 x 16 base matrix.
BASE_R3_4 = (
    (35, 19, 41, 22, 40, 41, 39,  6, 28, 18, 17,  3, 28, -1, -1, -1),
    (29, 30,  0,  8, 33, 22, 17,  4, 27, 28, 20, 27, 24, 23, -1, -1),
    (37, 31, 18, 23, 11, 21,  6, 20, 32,  9, 12, 29, -1,  0, 13, -1),
    (25, 22,  4, 34, 31,  3, 14, 15,  4, -1, 14, 18, 13, 13, 22, 24),
)

BASE_MATRICES = {"1/2": BASE_R1_2, "3/4": BASE_R3_4}

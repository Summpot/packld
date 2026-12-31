# PLZ block format, version 5

The enclosing record supplies the stored length, the original length (1 to 1,048,576 bytes), alignment padding and any inverse transform. Equal lengths select a raw copy. A two-byte compressed block `52 xx` in hexadecimal repeats byte `xx` to the original length. Every packed image carries its own decoder.

## Layout

Multi-byte integers are little-endian except for the two-byte frequency encoding.

| Field | Encoding |
| --- | --- |
| Mode | One byte, listed below |
| Extra bit count | Unsigned 32-bit integer |
| Literal count | Unsigned 24-bit integer, at most the output length |
| Dictionary word count | One byte, 0–223 |
| Token count | Unsigned 24-bit integer, 1 to `floor(output_length / 2) + 1` |
| Phrase dictionary | The declared number of 16-bit words |
| Sequence models | One literal length table, one match length table, four distance tables and one alignment table |
| Literal models | One or four 512-slot tables in context order |
| Extra bits | Low bit first, zero-padded to a byte boundary |
| Refill words | Unsigned 16-bit integers in decoder consumption order |
| Starting states | Four unsigned 32-bit integers |

Each literal length symbol counts as a token. A phrase consumes one token regardless of how many triples it expands to.

## Literal modes

| Hex | Representation | Table for each literal |
| --- | --- | --- |
| `50` | Direct | 0 |
| `51` | Residual | 0 |
| `53` | Position | `i & 3` |
| `54` | Previous byte in the same lane | `literal[i - 4] >> 6`, or 0 for the first four literals |

All four modes stage literals at the end of the output buffer and decode them in groups of four. Here `i` is the ordinal in the literal stream. Matches consume no literal positions. A residual is the difference modulo 256 from the byte at the most recent match distance. The prediction is zero when the source precedes the start of the block. Update recent distances only after emitting the literals.

## Models

| Model | Tables | Symbols | Slots per table |
| --- | ---: | --- | ---: |
| Literal length or phrase | 1 | 0–32 plus one tag per dictionary word | 256 |
| Match length minus two | 1 | 0–79 | 256 |
| Distance | 4 | 0–41 | 256 |
| `align4` | 1 | 0–15 | 64 |
| Staged literal | 1 or 4 | 0–255 | 512 |

Read frequencies in symbol order until all slots are filled. Trailing zeros are implicit. Reject an interval extending past the last slot, an incomplete table or a symbol outside the alphabet.

| First byte `b` in decimal | Meaning |
| --- | --- |
| 0–127 | A frequency of `b` |
| 128–130 | A frequency of `256 * (b - 128) + next_byte`, at least 128 |
| 131–191 | A run of `b - 129` absent symbols |
| 192–255 | Skip `1 + (b & 15)` absent symbols and assign the next symbol frequency `1 + ((b >> 4) & 3)` |

For a table of `N` slots and a state `x`, find the interval `[start, start + freq)` containing `x % N`. Emit that symbol and set `x = freq * floor(x / N) + x % N - start`. When the result is less than 65,536, shift it left 16 bits and append the next refill word. Starting states must be at least 65,536. All four states must finish at exactly 65,536.

## Decoding order

1. Decode literal `i` in lane `i & 3`. A complete group takes its refill words in ascending lane order. A partial final group updates only the active lanes.
2. Decode a literal length symbol `l` in lane 0. A phrase tag expands into triples without further sequence symbols.
3. For ordinary triples, decode match symbol `m` in lane 1 and the distance code in lane 2. Select distance table `2 * (m < 2) + (l == 0)`, treating true as one. For codes 11 and above decode `align4` in lane 1.
4. Consume extra bits in literal length, match length and distance order. Emit the literal run. All lanes share one refill stream.
5. If the literals complete the output, both remaining symbols must be zero. Otherwise update the recent distances and copy the match forward, allowing overlap. A match can finish the block without a terminal token.

Finish exactly at the output length. Reject any unconsumed token, literal, extra bit, refill word or dictionary continuation. A match must stay within already decoded bytes and leave room for every remaining literal.

## Lengths and distances

An extended value with width `w` is `2^w` plus the next `w` extra bits.

| Model | Direct code | Extended code |
| --- | --- | --- |
| Literal length | 0–15 give the value | 16–32 use `w = code - 12` |
| Match length minus two | 0–63 give the value | 64–79 use `w = code - 60` |

Match values 16–63 have two representations. The encoder assigns a direct symbol when its observed count is at least half a slot in the 256-slot model. Rarer values share an extended symbol and carry their low bits separately.

The four recent distances start at `[1, 4, 8, 16]`. Codes 0–3 select an entry and move it to the front, preserving the order of the others. A new distance displaces the oldest entry.

| Distance code | Position slot `s` | Distance |
| --- | --- | --- |
| 4–10 | `code - 3` | `value(s)` |
| 11–41 | `code - 10` | `16 * value(s) + align4` |

For `s < 4`, `value(s) = s`. Otherwise let `w = floor(s / 2) - 1`. The slot supplies the leading one and one mantissa bit. Read `w` raw bits and compute `value(s) = ((2 + (s & 1)) << w) | raw`. For distances of at least 16 the raw bits sit between the mantissa and the four entropy-coded low bits.

## Phrase dictionary

A literal length symbol `s >= 33` starts a phrase at dictionary word `s - 33`. Expand consecutive words until the high bit is set. Each word contains a literal length in bits 0–3, a match length minus two in bits 4–9 and a distance code in bits 10–14. Reject codes above 10 and any read past the dictionary. Entries can share suffixes and cannot contain nested references. Distance bits stay in the extra-bit stream. Prediction and recent distances advance for every expanded sequence.

## Storage and parsing

The decoder stages four literals at a time. On x86-64 the four rANS states use independent integer multiplies and table loads. On AArch64 a NEON shuffle distributes refill words to the lanes selected by a four-bit mask. The state trailer supplies readable lookahead. Both architectures finish partial groups with scalar operations.

Each PLZ decoder uses stack-resident tables. PE kernels probe guard pages before touching the model area. Residual prediction uses a 16-byte vector when the predictor lies entirely before the literal run and the write cannot overwrite unread literals. Short overlapping matches double their initialized prefix until they can use full-width copies.

The encoder seeds the models with a lazy parse. Sparse matches and trivial parses can skip the forward search. Hash chains have a depth limit of 128 for inputs up to 64 KiB and 64 for larger blocks. Two-byte matches are eligible at recent distances or within 1,024 bytes. The search caches increasing-length matches independently of recent offsets, retaining at most four pairs per input byte on average.

Each forward pass uses the preceding parse's normalized symbol prices in units of 1/64 bit. At a byte boundary the encoder compares the cheapest path ending in a match with an open literal run. Each path maintains its own recent offsets and literal context. The price of closing a run includes its length, the chosen distance row, extra bits, alignment symbol and match length. Only the next 128 positions retain full path state. Earlier positions retain the incoming sequence for backtracking. A match of at least 128 bytes jumps directly to the longest endpoint and clears the window.

The encoder serializes each new parse before updating the model. It stops on an unchanged parse or after six passes. From the second pass onward, continuing requires a reduction of at least eight bytes and 0.25% of the previous minimum. For blocks with many short matches the encoder also tries a final pass that charges an extra 2.5 bits per sequence to reduce decoder iterations.

All parses of an independent block share one size budget. The encoder considers streams up to 0.5% larger than the smallest aligned stream, rounding the allowance down to whole eight-byte units. It scores candidates using aligned size, sequence and literal work, and table setup. The size floor for further searches always comes from the smallest stream.

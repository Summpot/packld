# PLZ block format, version 5

The enclosing record supplies the stored length, the original length (1 to 1,048,576 bytes), alignment padding and any inverse transform. Equal lengths select a raw copy. A two-byte compressed block `52 xx` in hexadecimal repeats byte `xx` to the original length. Every packed image carries its own decoder.

## Layout

Multi-byte integers are little-endian except for the two-byte frequency encoding.

| Field | Encoding |
| --- | --- |
| Mode | One byte, listed below |
| Extra bit count | Unsigned 32-bit integer |
| Literal count | Unsigned 24-bit integer, at most the output length |
| Dictionary word count | One byte, 0–223, zero for Order-1 |
| Token count | Unsigned 24-bit integer, 1 to `floor(output_length / 2) + 1` |
| Phrase dictionary | The declared number of 16-bit words |
| Context map | 256 bytes for Order-1 only |
| Sequence models | Four literal length tables, one match length table, four distance tables and one alignment table |
| Literal models | Tables in context order, followed by the escape table for Order-1 |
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
| `55` | Inline Order-1 | `map[previous] & 15` |

The first four modes stage literals at the end of the output buffer. Here `i` is the ordinal in the literal stream. Matches consume no literal positions. A residual is the difference modulo 256 from the byte at the most recent match distance. The prediction is zero when the source precedes available history. Update recent distances only after emitting the literals.

Order-1 writes each literal directly to its final position. The predecessor is the immediately preceding output byte, including the last byte of a match. At the start of a block, use the last byte of supplied history or zero if there is no history. The encoder compares `previous >> 4` against grouping predecessor bytes with similar successor distributions. The low four map bits select one of 16 literal tables. Bits 4 and 5 independently select a literal length table using the predecessor at the start of a sequence.

Each primary Order-1 row has 256 slots. Symbol 255 signals one more symbol from a shared 512-slot table. This table holds byte 255 and infrequent bytes omitted from individual rows. The escape applies only once.

## Models

| Model | Tables | Symbols | Slots per table |
| --- | ---: | --- | ---: |
| Literal length or phrase | 4 | 0–32 plus one tag per dictionary word | 256 |
| Match length minus two | 1 | 0–79 | 256 |
| Distance | 4 | 0–41 | 256 |
| `align4` | 1 | 0–15 | 64 |
| Staged literal | 1 or 4 | 0–255 | 512 |
| Order-1 literal | 16 | 0–255 | 256 |
| Escaped byte | 1 | 0–255 | 512 |

Read frequencies in symbol order until all slots are filled. Trailing zeros are implicit. Reject an interval extending past the last slot, an incomplete table or a symbol outside the alphabet.

| First byte `b` in decimal | Meaning |
| --- | --- |
| 0–127 | A frequency of `b` |
| 128–130 | A frequency of `256 * (b - 128) + next_byte`, at least 128 |
| 131–191 | A run of `b - 129` absent symbols |
| 192–255 | Skip `1 + (b & 15)` absent symbols and assign the next symbol frequency `1 + ((b >> 4) & 3)` |

For a table of `N` slots and a state `x`, find the interval `[start, start + freq)` containing `x % N`. Emit that symbol and set `x = freq * floor(x / N) + x % N - start`. When the result is less than 65,536, shift it left 16 bits and append the next refill word. Starting states must be at least 65,536. All four states must finish at exactly 65,536.

## Decoding order

1. In staged modes, decode literal `i` in lane `i & 3`. A complete group takes its refill words in ascending lane order. A partial final group updates only the active lanes. Order-1 skips this step.
2. Decode a literal length symbol `l` in lane 0. Staged modes use table zero. A phrase tag expands into triples without further sequence symbols.
3. For ordinary triples, decode match symbol `m` in lane 1 and the distance code in lane 2. Select distance table `2 * (m < 2) + (l == 0)`, treating true as one. For codes 11 and above decode `align4` in lane 1.
4. Consume extra bits in literal length, match length and distance order. Emit the literal run. Order-1 uses lane 3 for each primary symbol and any escape. All lanes share one refill stream.
5. If the literals complete the output, both remaining symbols must be zero. Otherwise update the recent distances and copy the match forward, allowing overlap. A match can finish the block without a terminal token.

Finish exactly at the output length. Reject any unconsumed token, literal, extra bit, refill word or dictionary continuation. A match must start in existing history and leave room for every remaining literal.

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

SSE4.1 and NEON kernels decode groups of four staged literals. A four-bit mask identifies lanes that need a refill. A shuffle distributes the selected words from an eight-byte load and the cursor advances by twice the population count. The state trailer supplies readable lookahead. The scalar path handles tails and x86-64 processors without SSSE3, SSE4.1 and POPCNT.

The decoder uses stack-resident tables and needs no heap allocation. PE kernels probe guard pages. The compact single-worker PE decoder accepts raw copies, repeats and dictionary-free modes `50`, `53`, `54` and `55`. The full decoder also supports residuals and phrases.

The encoder seeds its models with a lazy parse. Sparse matches and trivial parses skip backward search. The backward search follows up to 128 links per chain for inputs up to 64 KiB including history, and 64 for longer inputs. To justify a second pass, the first must reduce the smallest serialized size by at least 1% for blocks up to 64 KiB, 1/28 for blocks through 512 KiB, or 1/16 for larger blocks.

Each backward pass freezes the preceding parse's recent offsets and normalized prices in units of 1/64 bit. The match finder considers two-byte matches at recent distances or within 1,024 bytes. Distance prices include the selected row, raw bits and alignment symbol. Order-1 literal prices use the actual predecessor at every candidate position, including positions covered by a match in the preceding parse.

For a literal run from `i` to `j`, the suffix cost is the literal prefix-sum difference plus the run length price and the cheapest match at `j` including its own suffix. Empty runs have a separate distance model. Range minima cover each extended length bucket. The encoder serializes each candidate with its actual history. A fixed Order-1 trial within 1/32 of the best staged size qualifies for learned groups. When learned rows beat staging and at least one in 32 literals escapes across 32,768 or more literals, the encoder also tries denser primary rows.

All parses of an independent block share one size budget. The encoder considers streams up to 0.5% larger than the smallest aligned stream, rounding the allowance down to whole eight-byte units. It scores candidates using aligned size, sequence and literal work, table setup and escape counts. The size floor for further searches always comes from the smallest stream.

## Random-access executable chunks

The optional executable chunk container divides the compressed code suffix into 32 KiB chunks. Only the final physical chunk can be short. Logical chunk zero and the physical entry chunk exchange indices. This permutation is its own inverse.

The header consists of six little-endian `u32` values in the following order.

| Field | Meaning |
| --- | --- |
| `raw` | Output bytes in the code suffix |
| `entry` | Physical index of logical chunk zero |
| `count` | Number of chunks |
| `prefetch` | 1 to request a background worker, otherwise 0 |
| `tables` | Shared model bytes, excluding padding |
| `dictionary` | Decoded code dictionary bytes, at most 65,536 |

The header precedes `count + 1` pairs of `u32` values. Clear bit 0 of the first value to get the eight-byte aligned block offset from the start of the container. A set bit selects a standalone record with local models, including raw copies and repeats. A clear bit selects the shared Order-1 model. The second value indexes an array of `u16` relocation offsets within each chunk. Adjacent pairs delimit both ranges. The last pair gives the end of both streams. PE stores relocation offsets immediately after the restore descriptors. ELF has empty relocation ranges.

The shared model follows the index. It contains the 256-byte context map, ten sequence tables, sixteen Order-1 rows and the escape table, in ordinary v5 order. Zero padding aligns the following record to eight bytes. A shared block omits these fields between its twelve-byte prefix and the extra bits. Its mode is `55` and it has no phrase dictionary. Recent distances and all four rANS states restart per block. An image using only local models can omit the shared model.

A nonempty code dictionary occupies one block between the padded model and the first chunk record. The encoder ranks 256-byte spans by coverage of eight-byte sequences across cold chunks. It discounts sequences already selected and places the chosen spans in source order. For at most four chunks the encoder compares complete plans with and without the dictionary, including headers and padding. Otherwise it estimates savings from initial parses of up to eight evenly spaced cold chunks and charges for storing the dictionary.

Workers reuse an index of the common entry and dictionary history (up to 96 KiB). The encoder combines initial parses in chunk order, reprices matches once against the pooled model and rebuilds the shared tables. It tries independent compression for missing records and chunks costing at least seven bits per byte. If the shared model cannot pay for itself, the remaining chunks use local encoding too.

Startup expands the shared tables once. It decodes chunk zero with empty history, applies inverse BCJ and retains its bytes before relocation. The dictionary decodes against those bytes and extends the history. The combined history and tables become read-only. Each cold chunk starts with that same history, regardless of which chunks have already faulted. No chunk depends on the address or restoration order of any other cold chunk.

The BCJ scan stays within one chunk. Its positions are relative to the start of the code suffix, so instructions in different chunks can share a normalized target. After inverse BCJ, the runtime replays only the current chunk's relocations and publishes the completed pages as executable and read-only.

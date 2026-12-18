# Performance

This table is the comparative snapshot generated for `http_headers` 0.1.4. It
is not a promise of current timing on different hardware or dependency
versions; use the repository's metabench targets to measure the current
checkout.

Each cell reports Criterion's primary wall-clock estimate, Callgrind instruction
count, allocation count, and total allocated bytes for one typed decode and
read. Benchmarks consume the decoded value and force comparable semantic work
when `headers 0.4.1` defers parsing. Setup uses a prebuilt `HeaderMap` outside
the measured operation. Criterion uses a 1 s warm-up, 3 s measurement period,
and 60 samples per arm. Each cell is formatted as time, instructions, then
allocation count / allocated bytes. `n/a` means `headers 0.4.1` does not
provide that typed header.

| Header | `headers 0.4.1` | `http_headers` (owned) | `http_headers` (borrowed) |
|---|---:|---:|---:|
| Accept | n/a | 385.8 ns<br>1,269 instr<br>1 allocs / 24 B | 330.9 ns<br>967 instr<br>0 allocs / 0 B |
| Accept-Encoding | n/a | 116.1 ns<br>576 instr<br>0 allocs / 0 B | 61.6 ns<br>361 instr<br>0 allocs / 0 B |
| Accept-Language | n/a | 136.3 ns<br>628 instr<br>0 allocs / 0 B | 98.5 ns<br>414 instr<br>0 allocs / 0 B |
| Accept-Ranges | 39.9 ns<br>357 instr<br>1 allocs / 24 B | 50.7 ns<br>298 instr<br>0 allocs / 0 B | 46.8 ns<br>281 instr<br>0 allocs / 0 B |
| Access-Control-Allow-Credentials | 14.4 ns<br>136 instr<br>0 allocs / 0 B | 15.5 ns<br>155 instr<br>0 allocs / 0 B | 15.9 ns<br>153 instr<br>0 allocs / 0 B |
| Access-Control-Allow-Headers | 156.0 ns<br>1,778 instr<br>2 allocs / 36 B | 122.0 ns<br>826 instr<br>0 allocs / 0 B | 78.1 ns<br>617 instr<br>0 allocs / 0 B |
| Access-Control-Allow-Methods | 93.6 ns<br>952 instr<br>1 allocs / 24 B | 122.4 ns<br>655 instr<br>0 allocs / 0 B | 35.7 ns<br>377 instr<br>0 allocs / 0 B |
| Access-Control-Allow-Origin | 138.5 ns<br>959 instr<br>2 allocs / 43 B | 75.9 ns<br>597 instr<br>0 allocs / 0 B | 44.8 ns<br>473 instr<br>0 allocs / 0 B |
| Access-Control-Expose-Headers | 165.1 ns<br>1,437 instr<br>2 allocs / 36 B | 121.1 ns<br>750 instr<br>0 allocs / 0 B | 56.4 ns<br>549 instr<br>0 allocs / 0 B |
| Access-Control-Max-Age | 24.2 ns<br>237 instr<br>0 allocs / 0 B | 22.0 ns<br>203 instr<br>0 allocs / 0 B | 19.9 ns<br>203 instr<br>0 allocs / 0 B |
| Access-Control-Request-Headers | 195.3 ns<br>1,739 instr<br>2 allocs / 36 B | 137.0 ns<br>826 instr<br>0 allocs / 0 B | 76.6 ns<br>617 instr<br>0 allocs / 0 B |
| Access-Control-Request-Method | 25.3 ns<br>183 instr<br>0 allocs / 0 B | 28.5 ns<br>184 instr<br>0 allocs / 0 B | 20.6 ns<br>167 instr<br>0 allocs / 0 B |
| Allow | 96.6 ns<br>957 instr<br>1 allocs / 24 B | 94.8 ns<br>550 instr<br>0 allocs / 0 B | 38.8 ns<br>352 instr<br>0 allocs / 0 B |
| Authorization (Basic) | 91.5 ns<br>906 instr<br>1 allocs / 18 B | 122.5 ns<br>636 instr<br>0 allocs / 0 B | 50.9 ns<br>451 instr<br>0 allocs / 0 B |
| Authorization (Bearer) | 37.9 ns<br>449 instr<br>1 allocs / 24 B | 93.4 ns<br>616 instr<br>1 allocs / 24 B | 48.3 ns<br>401 instr<br>0 allocs / 0 B |
| Cache-Control | 146.4 ns<br>1,250 instr<br>0 allocs / 0 B | 138.3 ns<br>976 instr<br>0 allocs / 0 B | 77.4 ns<br>768 instr<br>0 allocs / 0 B |
| Content-Length | 25.9 ns<br>279 instr<br>0 allocs / 0 B | 28.9 ns<br>235 instr<br>0 allocs / 0 B | 28.3 ns<br>235 instr<br>0 allocs / 0 B |
| Content-Range | 83.6 ns<br>931 instr<br>0 allocs / 0 B | 103.6 ns<br>646 instr<br>0 allocs / 0 B | 55.5 ns<br>518 instr<br>0 allocs / 0 B |
| Content-Security-Policy | n/a | 82.5 ns<br>487 instr<br>1 allocs / 24 B | 14.2 ns<br>135 instr<br>0 allocs / 0 B |
| Content-Type | 129.7 ns<br>1,363 instr<br>1 allocs / 31 B | 91.9 ns<br>360 instr<br>0 allocs / 0 B | 21.4 ns<br>195 instr<br>0 allocs / 0 B |
| ETag | 29.6 ns<br>321 instr<br>1 allocs / 24 B | 94.1 ns<br>392 instr<br>0 allocs / 0 B | 51.8 ns<br>258 instr<br>0 allocs / 0 B |
| Host | 90.6 ns<br>642 instr<br>2 allocs / 40 B | 122.0 ns<br>629 instr<br>0 allocs / 0 B | 83.8 ns<br>604 instr<br>0 allocs / 0 B |
| If-Match | 90.0 ns<br>1,293 instr<br>2 allocs / 49 B | 114.4 ns<br>838 instr<br>0 allocs / 0 B | 65.4 ns<br>644 instr<br>0 allocs / 0 B |
| If-Modified-Since | 87.9 ns<br>919 instr<br>0 allocs / 0 B | 92.7 ns<br>540 instr<br>0 allocs / 0 B | 48.7 ns<br>434 instr<br>0 allocs / 0 B |
| If-None-Match | 90.8 ns<br>1,319 instr<br>2 allocs / 49 B | 115.1 ns<br>815 instr<br>0 allocs / 0 B | 63.6 ns<br>650 instr<br>0 allocs / 0 B |
| If-Range | 36.1 ns<br>334 instr<br>1 allocs / 24 B | 81.1 ns<br>373 instr<br>0 allocs / 0 B | 26.9 ns<br>266 instr<br>0 allocs / 0 B |
| If-Unmodified-Since | 172.5 ns<br>919 instr<br>0 allocs / 0 B | 327.1 ns<br>540 instr<br>0 allocs / 0 B | 89.2 ns<br>434 instr<br>0 allocs / 0 B |
| Last-Modified | 178.7 ns<br>919 instr<br>0 allocs / 0 B | 196.0 ns<br>540 instr<br>0 allocs / 0 B | 88.2 ns<br>434 instr<br>0 allocs / 0 B |
| Location | 43.9 ns<br>255 instr<br>1 allocs / 24 B | 182.0 ns<br>934 instr<br>1 allocs / 24 B | 148.2 ns<br>668 instr<br>0 allocs / 0 B |
| Range | 70.4 ns<br>320 instr<br>1 allocs / 24 B | 123.0 ns<br>419 instr<br>0 allocs / 0 B | 60.4 ns<br>333 instr<br>0 allocs / 0 B |
| Referrer-Policy | 153.1 ns<br>751 instr<br>0 allocs / 0 B | 155.7 ns<br>529 instr<br>0 allocs / 0 B | 191.7 ns<br>263 instr<br>0 allocs / 0 B |
| Sec-WebSocket-Accept | 91.5 ns<br>255 instr<br>1 allocs / 24 B | 174.4 ns<br>344 instr<br>0 allocs / 0 B | 47.1 ns<br>213 instr<br>0 allocs / 0 B |
| Sec-WebSocket-Extensions | n/a | 101.5 ns<br>488 instr<br>0 allocs / 0 B | 30.4 ns<br>223 instr<br>0 allocs / 0 B |
| Sec-WebSocket-Key | 49.1 ns<br>255 instr<br>1 allocs / 24 B | 97.7 ns<br>344 instr<br>0 allocs / 0 B | 36.3 ns<br>213 instr<br>0 allocs / 0 B |
| Sec-WebSocket-Protocol | n/a | 91.7 ns<br>508 instr<br>0 allocs / 0 B | 29.3 ns<br>248 instr<br>0 allocs / 0 B |
| Sec-WebSocket-Version | 14.0 ns<br>138 instr<br>0 allocs / 0 B | 26.6 ns<br>157 instr<br>0 allocs / 0 B | 25.8 ns<br>157 instr<br>0 allocs / 0 B |
| Server | 47.5 ns<br>394 instr<br>1 allocs / 24 B | 90.4 ns<br>451 instr<br>0 allocs / 0 B | 45.6 ns<br>318 instr<br>0 allocs / 0 B |
| Set-Cookie | 70.9 ns<br>555 instr<br>2 allocs / 184 B | 139.4 ns<br>557 instr<br>1 allocs / 24 B | 38.1 ns<br>220 instr<br>0 allocs / 0 B |
| Strict-Transport-Security | 149.0 ns<br>1,346 instr<br>0 allocs / 0 B | 85.6 ns<br>391 instr<br>0 allocs / 0 B | 37.9 ns<br>295 instr<br>0 allocs / 0 B |
| User-Agent | 50.6 ns<br>513 instr<br>1 allocs / 24 B | 90.8 ns<br>491 instr<br>1 allocs / 24 B | 31.2 ns<br>264 instr<br>0 allocs / 0 B |
| Vary | 79.2 ns<br>1,137 instr<br>1 allocs / 24 B | 85.2 ns<br>644 instr<br>0 allocs / 0 B | 44.9 ns<br>458 instr<br>0 allocs / 0 B |
| X-Content-Type-Options | n/a | 127.9 ns<br>331 instr<br>0 allocs / 0 B | 41.1 ns<br>207 instr<br>0 allocs / 0 B |

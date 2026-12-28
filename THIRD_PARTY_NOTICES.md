# Third-Party Notices

This project includes protocol definitions, framing codecs, and core interoperability modules adapted from or vendoring the following third-party open-source projects:

## ZeroFormStudio/HyperClix
- Repository: https://github.com/ZeroFormStudio/HyperClix
- License: MIT License
- Copyright (c) 2026 linglitel

Modifications made for Mi HyperConnect Lite (Rust Edition):
- Replaced OpenSSL bindings with RustCrypto crates (`aes-gcm`, `p256`, `ecdsa`, `x509-cert`, `der`, `sha1`, `sha2`, `hkdf`, `subtle`) to support OpenSSL-free cross-platform builds on Windows and Linux (only `skywind3000/kcp`'s single-file C implementation `ikcp.c` is compiled via `cc`).
- Scoped `crates/core` to cross-platform LAN discovery (`mdns-sd`), KCP transport, QR account login + `usersCard` avatar lookup, Lyra session management, MiShare/MiExpress bidirectional file transfer, and Universal Clipboard protocol sync.
- Built a native Light-Mode `eframe`/`egui` + `tray-icon` + CLI cross-platform frontend (`crates/app`) implementing the 3-step setup wizard and customizable feature hub.

MIT License notice for ZeroFormStudio/HyperClix:

```text
MIT License

Copyright (c) 2026 linglitel

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## simple-dns (Linux)

- Repository: https://github.com/balliegojr/simple-dns
- Used for parsing and encoding supplemental DNS-SD queries and replies.

```text
MIT License

Copyright (c) 2021 Ilson Roberto Balliego Junior

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Optional Linux desktop player

`scripts/desktop-player.c` can be built separately against system-provided [FFmpeg](https://ffmpeg.org/legal.html) (libavformat, libavcodec, libavutil and libswscale; license depends on the distribution's build options) and [SDL2](https://www.libsdl.org/license.php) (zlib license, including compatible SDL2 implementations). Neither the player nor these libraries are included in the standard Rust binary. Check the applicable licenses of your installed libraries before redistributing a build.

## Optional HyperConnect artwork

This fork includes 31 optional PNGs in [artwork/hc644](artwork/hc644/), extracted or rendered from Xiaomi HyperConnect for Windows 2.0.6.644. Xiaomi artwork and trademarks belong to their respective rights holders and are not licensed under this project's MIT license. This project grants no rights to those assets. No Xiaomi executables, DLLs, drivers or SDKs are included.

The `check`, `chevron-left`, `chevron-right`, `info`, `monitor` and `x` PNGs are rasterized versions of [Lucide](https://github.com/lucide-icons/lucide) icons derived from Feather, with strokes adapted for tinting. See [LICENSE.lucide](artwork/hc644/LICENSE.lucide) for the ISC and MIT notices.

## skywind3000/kcp
- Repository: https://github.com/skywind3000/kcp
- Vendored under `crates/core/vendor/kcp/` (`ikcp.c`, `ikcp.h`, `LICENSE`)
- License file: [crates/core/vendor/kcp/LICENSE](crates/core/vendor/kcp/LICENSE)
- License: MIT License
- Copyright (c) 2017 Lin Wei (skywind3000 at gmail.com)

MIT License notice (copied verbatim from `crates/core/vendor/kcp/LICENSE`):

```text
MIT License

Copyright (c) 2017 Lin Wei (skywind3000 at gmail.com)

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

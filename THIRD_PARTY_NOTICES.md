# Third-party notices

SaveVault includes code and data from the projects below.

## Ludusavi

- Project: https://github.com/mtkennerly/ludusavi
- Used in: `src/detect/title.rs` (title normalisation rules and test cases, adapted),
  `src/ludusavi_import.rs` (the on-disk backup format it reads follows Ludusavi's
  `mapping.yaml` structure).
- Licence: MIT

```
MIT License

Copyright (c) 2020 Matthew T. Kennerly (mtkennerly)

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

## Ludusavi Manifest (save location data)

- Project: https://github.com/mtkennerly/ludusavi-manifest
- Used as: the save location database SaveVault downloads at run time. The data is compiled
  from PCGamingWiki; see that project for its terms.

## Nunito (the window's font)

- Project: https://github.com/googlefonts/nunito (file from https://github.com/google/fonts/tree/main/ofl/nunito)
- Included as: `assets/fonts/Nunito-wght.ttf` (the variable `Nunito[wght].ttf`, unmodified),
  compiled into the SaveVault program and drawn at two weights. Its licence is also in
  `assets/fonts/Nunito-OFL.txt`.
- Licence: SIL Open Font License 1.1

```
Copyright 2014 The Nunito Project Authors (https://github.com/googlefonts/nunito)

This Font Software is licensed under the SIL Open Font License, Version 1.1.
This license is copied below, and is also available with a FAQ at:
http://scripts.sil.org/OFL


-----------------------------------------------------------
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded, 
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.
```

## eframe (a patched copy)

- Project: https://github.com/emilk/egui (eframe 0.37.0)
- Used in: `vendor/eframe/`, built instead of the crates.io release through
  `[patch.crates-io]`. One change, described in `vendor/eframe/PATCHED.md`: a failed buffer
  swap of the main window no longer closes the app.
- Licence: MIT OR Apache-2.0; SaveVault uses it under MIT, as published in the egui
  repository (`LICENSE-MIT`, https://github.com/emilk/egui/blob/main/LICENSE-MIT)

## Git (in the release packages)

- Project: https://git-scm.com (source: https://github.com/git/git)
- Included as: the separate `git` program SaveVault runs for its snapshot repository. It is
  not linked into SaveVault, so SaveVault's own MIT licence is unaffected.
  - Windows zip: MinGit 2.56.1 from Git for Windows, in `git\`
    (https://github.com/git-for-windows/git/releases/tag/v2.56.1.windows.1, which also holds
    its source and the licences of the components it bundles).
  - macOS app: git 2.56.1 built unmodified from
    https://mirrors.edge.kernel.org/pub/software/scm/git/git-2.56.1.tar.xz, in
    `Contents/Resources/git`.
  - Linux AppImage: Ubuntu 22.04's `git` package (source: https://launchpad.net/ubuntu/+source/git)
    with the shared libraries its HTTPS helper uses (libcurl, GnuTLS, Kerberos, libidn2,
    nghttp2 and their dependencies; sources via https://launchpad.net/ubuntu/jammy), in
    `usr/lib`. These libraries are under their own licences (MIT/BSD style and LGPL).
- Licence: GNU General Public License version 2
  (https://www.gnu.org/licenses/old-licenses/gpl-2.0.txt)

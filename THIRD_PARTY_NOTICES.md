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

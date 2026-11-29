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

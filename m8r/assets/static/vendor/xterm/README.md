# xterm.js

The terminal that a terminal's page shows: [xterm.js](https://xtermjs.org), under the MIT
license. m8r serves these files itself, as they are in the packages on npm. The page loads
nothing from another site, and m8r needs no Node.

| Package            | Version | Files                                          |
| ------------------ | ------- | ---------------------------------------------- |
| `@xterm/xterm`     | 6.0.0   | `xterm.js`, `xterm.css`, `LICENSE.xterm`       |
| `@xterm/addon-fit` | 0.11.0  | `addon-fit.js`, `LICENSE.addon-fit`            |

The packages' source maps stay out: they are four times the size of the code.

## To get another version

Get each package from npm, check it, and copy its files here under the names above:

```sh
curl -fsSLO https://registry.npmjs.org/@xterm/xterm/-/xterm-6.0.0.tgz
curl -fsSLO https://registry.npmjs.org/@xterm/addon-fit/-/addon-fit-0.11.0.tgz
# Each must print the package's `dist.integrity`, as
# https://registry.npmjs.org/@xterm/xterm/6.0.0 gives it, without the `sha512-` in front.
openssl dgst -sha512 -binary xterm-6.0.0.tgz | openssl base64 -A
openssl dgst -sha512 -binary addon-fit-0.11.0.tgz | openssl base64 -A
tar -xzf xterm-6.0.0.tgz package/lib/xterm.js package/css/xterm.css package/LICENSE
cp package/lib/xterm.js xterm.js && cp package/css/xterm.css xterm.css
cp package/LICENSE LICENSE.xterm
tar -xzf addon-fit-0.11.0.tgz package/lib/addon-fit.js package/LICENSE
cp package/lib/addon-fit.js addon-fit.js && cp package/LICENSE LICENSE.addon-fit
```

Then put the new versions in this file and in `src/controllers/terminals.rs` (`XTERM`,
`XTERM_FIT`), and the new checksums below (`shasum -a 256 xterm.js xterm.css addon-fit.js`).
A test compares all three, so a file that changed by accident shows.

Then check what the new xterm.js answers by itself. The page's script
(`assets/static/terminals.js`) has a list of the sequences that xterm.js answers, to tell an
answer from what someone typed. In `xterm.js`, that's each `triggerDataEvent(` whose second
argument isn't true (`!0`): an answer to a sequence that the list lacks goes to the terminal
from every page that shows it. Two of those calls answer no sequence, and the list has
nothing for them: they report that the focus came to the terminal or went, when it does.

```
14903579ff54664cd72f8e8699e6961a6272c21863ec1c3b118cdc8af5d4a972  xterm.js
854a7c0fb70e8b1a083c16797ab827299fb18744f5ad34f227b48337e33293c6  xterm.css
ba3ea256ce0620a0992a197d6c9baea64823fc93d8da07a9e366ca9943c18527  addon-fit.js
```

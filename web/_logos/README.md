# Drop new web-tool logos here

One folder per project, named exactly like web/<Project>:

`
web/_logos/Whiteboard/favicon.svg
web/_logos/Whiteboard/logo-light.svg
web/_logos/Whiteboard/logo-dark.svg
`

Supported file names: avicon.svg, avicon.png, avicon.ico,
logo-light.svg, logo-dark.svg, icon.svg, dx-icon.svg,
dx-logo-light.svg, dx-logo-dark.svg, logotext.png.

Status-bar icons use the project's avicon.svg (also written to
ssets/icons/dx_web_tools/<id>-light-transparent.svg and -dark-transparent.svg).

`powershell
python scripts/replace-web-logos.py --report   # preview + refresh LOGOS.md
python scripts/replace-web-logos.py --apply    # copy into the editor and every project
`

See LOGOS.md, web/LOGOS.md and web/<Project>/LOGOS.md for the exact paths.

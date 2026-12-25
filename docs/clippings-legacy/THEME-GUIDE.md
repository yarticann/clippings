# clippings theme guide

## Make a theme

Create a plain text file named Night Harbor.json. Paste this example and edit the two colors.

```json
{
  "version": 1,
  "background": "#141B25",
  "accent": "#365D75"
}
```

Keep version at 1. Use six-digit hex colors in quotes or use null for a clippings default. Background controls the window color. Accent controls buttons and other highlighted controls. clippings chooses text colors for contrast.

## Import, preview, and share

1. Open Settings, select Appearance, and choose Import theme.
2. Select the JSON file. clippings previews it and adds it to the Theme dropdown under its filename.
3. Select Save settings to keep the theme in the dropdown. Choose another theme any time from the same list.
4. Select Export theme to share the colors currently shown in Appearance. Share the exported JSON file.

## Use a background image

In Settings > Miscellaneous, enable IDGAF mode and choose a PNG, JPEG, BMP, or GIF. Turning IDGAF mode off hides the background image and keeps your saved selection. clippings keeps a local copy of the image after you save. A shared theme JSON contains colors only, so share an image separately if you want someone to use the same background.

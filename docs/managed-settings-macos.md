# Managed settings on macOS

Starting with 0.1.0-beta.4, administrators can control **Check for new
versions** in Flectar Mail downloads for Mac. The switch stays visible
under **Settings → About → Updates**. A profile can turn checks on or off.
People still install updates themselves.

For PCs, see [Managed settings on Windows](managed-settings.md).

## Set up the profile

Open [FlectarMail.mobileconfig](../platform/macos/policy/FlectarMail.mobileconfig)
on GitHub and choose **Download raw file**. Review the unsigned sample
before deploying it. It turns off checks for all users of the Mac.

The [Managed Preferences payload](https://developer.apple.com/documentation/devicemanagement/managedpreferences)
uses the `com.flectar.mail` domain. Under `Forced`, set `CheckForUpdates` in
`mcx_preference_settings` to a Boolean. Names are case-sensitive.

| Value | What happens |
| --- | --- |
| `<false/>` | Stops scheduled checks, **Check now** and retries. Hides notices of versions found earlier. |
| `<true/>` | Checks GitHub once a day and offers **Check now**. |
| No policy | Uses the person's saved choice. Checks are on by default for new installations. |

If you change the sample, update its description and check the file with
`plutil -lint FlectarMail.mobileconfig`. Deploy it through your device
management service. For one user, use the user channel and set
[`PayloadScope`](https://developer.apple.com/documentation/devicemanagement/toplevel)
to `User`. Avoid assigning conflicting profiles to the same person.

## Verify the result

1. On a test Mac, turn on checks in Flectar Mail. Deploy the sample or
   [install it manually](https://support.apple.com/guide/mac-help/mh35561/mac).
2. Reopen Settings. The switch should be off, locked and labelled
   **Managed by your organization**. **Copy diagnostics** in **Settings →
   About** should include `CheckForUpdates (macOS profile): off`.
3. Remove the profile and reopen Settings. The switch should be on and
   editable again. A profile leaves the saved choice intact. Managed
   settings stay out of backups and sync.

Flectar Mail checks for a [forced value](https://developer.apple.com/documentation/corefoundation/cfpreferencesappvalueisforced%28_%3A_%3A%29)
at startup, when Settings opens, when the window regains focus and before
each update check or change to the preference. It also listens for changes
to the value. A request already sent may have reached GitHub. Flectar Mail
discards the result if checks have been disabled.

A one-time setting or an ordinary `defaults write` leaves the switch
editable. If macOS marks the key as forced but returns a number, a string
or no value, Flectar Mail stops checking and shows an error beside the
switch. The same applies if the app can't refresh preferences. Correct the
profile and reopen Settings.

Diagnostics show the last policy read by the app. Unknown forced names
in the app's domain have no effect. To help find typos, diagnostics list
names of up to 64 ASCII letters or digits and count other names without
copying them. The list is limited to 128 entries. Unknown values stay out
of diagnostics.

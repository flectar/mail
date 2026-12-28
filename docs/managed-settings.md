# Managed settings on Windows

Administrators can turn **Check for new versions** on or off for people
who installed Flectar Mail from the Windows setup program or ZIP. The
switch stays visible under **Settings → About → Updates**. When locked,
it says **Managed by your organization**. Versions before 0.1.0-beta.4 ignore
the policy.

For Macs, see [Managed settings on macOS](managed-settings-macos.md).

An MSIX installation, including the [Store package](microsoft-store.md),
never asks GitHub for updates. This policy has no effect on it. Use the
deployment channel that installed the package to update it.

## Set the policy

Use the two files from the same release,
[FlectarMail.admx](../platform/windows/policy/FlectarMail.admx) and
[en-US/FlectarMail.adml](../platform/windows/policy/en-US/FlectarMail.adml).
Open each file on GitHub and choose **Download raw file**.

### Group Policy

Add the ADMX file to the domain's [Central Store](https://learn.microsoft.com/en-us/troubleshoot/windows-client/group-policy/create-and-manage-central-store)
under `PolicyDefinitions` and the ADML file under `PolicyDefinitions\en-US`.
Edit the policy for the target computers or users. Under **Computer
Configuration** or **User Configuration**, go to **Policies → Administrative
Templates → Flectar Mail → Check for new versions**.

On a single computer, copy the ADMX file to `C:\Windows\PolicyDefinitions`
and the ADML file to `C:\Windows\PolicyDefinitions\en-US`. In Local Group
Policy Editor (`gpedit.msc`), go directly from **Computer Configuration** or
**User Configuration** to **Administrative Templates → Flectar Mail → Check
for new versions**.

### Microsoft Intune

In the admin center, go to **Devices → Manage devices → Configuration →
Import ADMX**. [Import both files](https://learn.microsoft.com/en-us/intune/device-configuration/settings-catalog/import-custom-admx-templates)
and wait for the import to finish. Create a **Windows 10 and later** policy
under **Templates → Imported Administrative templates (Preview)**. Choose
**Check for new versions** under **Flectar Mail** in the computer or user
settings and assign the profile to the intended groups.

To [replace an existing template](https://learn.microsoft.com/en-us/intune/device-configuration/settings-catalog/import-custom-admx-templates#replace-existing-admx-files),
record its settings and assignments, delete the profiles using it, delete
the old ADMX file, import the new pair and recreate the profiles and assignments.
Until the new profiles arrive, devices may use each person's saved choice.

### Choose how to check for updates

| Choice | Registry value | What happens |
| --- | --- | --- |
| Enabled | `REG_DWORD` 1 | Flectar Mail checks GitHub once a day and offers **Check now**. People install updates themselves. |
| Disabled | `REG_DWORD` 0 | Scheduled and manual checks, retries and notices of earlier results stop. |
| Not Configured | Value absent | The next applicable setting takes effect. |

## Verify the result

The [administrative template](https://learn.microsoft.com/en-us/windows/client-management/win32-and-centennial-app-policy-configuration)
uses the namespace `Flectar.Policies.Mail`, category `FlectarMail` and policy
name `CheckForUpdates`. All recognized values directly under this key are
enforced. Flectar Mail ignores subkeys.

Run these commands as the affected user after the policy has applied.

```powershell
reg.exe query "HKLM\Software\Policies\Flectar\Mail" /v CheckForUpdates
reg.exe query "HKCU\Software\Policies\Flectar\Mail" /v CheckForUpdates
```

The computer value wins. If it is absent, Flectar Mail reads the user
value. If both are absent, it uses the person's saved choice. New installations
start with checks on. Removing a policy leaves the saved choice intact.
Policies stay out of backups and sync.

Flectar Mail reads the policy at startup, when Settings opens, when the
window regains focus and before each check or change to the preference.
A request already sent may have reached GitHub. Flectar Mail discards
its result if checks have been disabled. Bring the window to the front
again to see a change made while Settings was open.

If a value has the wrong type or number, or Windows refuses access,
Flectar Mail stops checking and explains the problem beside the switch.
An unreadable computer policy also prevents a user override. Correct or
remove the offending value and reopen Settings.

**Copy diagnostics** in **Settings → About** shows the effective policy
and its source. Unknown names have no effect. To help find typos, diagnostics
include names of up to 64 ASCII letters or digits and count other names
without copying them. The list is limited to 128 entries per scope.
Unknown values are never copied.

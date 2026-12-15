# Press OK in the dialogs Windows itself shows around a passkey registration, until this process
# is ended: "Security key setup", before the key is asked, and "Passkey saved", after. Windows
# shows them for every site, so the probe does what its user would.
#
# Only the probe's own are confirmed. The first dialog names the user the page registers, in
# $Account, the run's session name. The second names only the site, so it is confirmed once the
# first was. Its OK button has the id of a Cancel button, so it is known by its name, which is
# the first one's in the system's language: a prompt to touch the key is never canceled.
param([string]$Account)
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$ui = [Windows.Automation.AutomationElement]
$scope = [Windows.Automation.TreeScope]
$all = [Windows.Automation.Condition]::TrueCondition
function Where-Is($property, $value) { New-Object Windows.Automation.PropertyCondition $property, $value }
$ok = $null
while ($true) {
  # The browser's window owns the dialog, so it is under that, not under the desktop.
  $dialogs = foreach ($owner in $ui::RootElement.FindAll($scope::Children, $all)) {
    $owner.FindAll($scope::Children, (Where-Is $ui::ClassNameProperty 'Credential Dialog Xaml Host'))
  }
  foreach ($dialog in $dialogs) {
    try {
      if (-not $ok) {
        $text = ($dialog.FindAll($scope::Descendants, $all) | ForEach-Object { $_.Current.Name }) -join ' '
        if (-not $text.Contains($Account)) { continue }
        $ok = $dialog.FindFirst($scope::Descendants, (Where-Is $ui::AutomationIdProperty 'OkButton')).Current.Name
      }
      $button = $dialog.FindFirst($scope::Descendants, (Where-Is $ui::NameProperty $ok))
      if ($button) { $button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke() }
    } catch { } # The dialog closed while it was read.
  }
  Start-Sleep -Milliseconds 200
}

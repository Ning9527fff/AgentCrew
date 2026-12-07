# Notification navigation

Completion and approval notifications carry a conversation ID. Clicking one opens
that exact private, project, or group session. Archived sessions remain readable;
deleted sessions produce an error instead of selecting a different session.

## Platform delivery

- macOS: UserNotifications posts under the AgentCrew app bundle. A retained
  delegate handles the default click action and reads the navigation URL from
  `userInfo`. Dismissal does not navigate. Run the packaged `.app`; bare development
  executables have no notification identity and deliberately do not use osascript.
- Windows: the toast uses the installed app identifier and protocol activation.
  The installer registers `agentcrew://`; install the new build before testing.
  The single-instance plugin forwards activation to an existing process. When no
  process exists, the deep-link plugin reads the startup URL.
- Linux: existing notify-send behavior is unchanged; notification clicks are not
  implemented by this change.

Both activation paths validate the URL and store the latest pending target in the
backend. The frontend subscribes before draining this target, after initial data
loads. Navigation requests run in order. Notification receipt alone still only
updates unread indicators and never switches conversations.

## Automated checks

- Rust: URL encoding/validation, exact target lookup for all three session kinds,
  archived/missing targets, Windows toast activation XML and escaping.
- Frontend: cold-start delivery, sequential navigation, recovery after a deleted
  target, and listener cleanup before registration completes.

## Installed-app acceptance checks

Run on both macOS and Windows; compilation and unit tests do not replace these:

1. Allow AgentCrew notifications. Complete a task in each session kind while the
   app is in the background. Click each notification and verify its exact session.
2. Repeat with the main window minimized and closed to the tray.
3. Leave a delivered notification, exit the app, then click it. Verify startup
   reaches the intended session. On Windows, also click from Notification Center.
4. Click notifications for different sessions in succession. Verify the final
   selection matches the last click and no second app instance remains.
5. Archive a notified session and click its notification; it must remain archived
   and open. Delete another notified session; clicking must show a missing-target
   error without opening an unrelated conversation.
6. Dismiss a notification; it must not navigate. A test notification should only
   bring the app forward. Existing mode and sound settings must still apply.

Notifications delivered by older versions retain their old click behavior.

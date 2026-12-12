# Velocity on Windows participant study

Recruit at least three first-time and three experienced Windows file-search users for the pilot. Use participant IDs and synthetic files. Ask whether the participant is comfortable taking part and record timing and outcomes without collecting personal filenames or account details.

## Moderator setup

Use an isolated standard-user Windows VM and record its build, display scale, and the exact version of Velocity, Explorer and RustyFiles. Restore the same VM snapshot before setting up each app. Keep file associations and the default folder handler at their original values. Prepare the same warm search scope and fixture layout before each timed trial.

Create a synthetic Projects folder containing two subfolders called Assets and Sibling. Add a PDF named `workspace-project report.pdf` and an older text file named `workspace-project notes.txt`. Put a second PDF with the same filename in Sibling. Prepare three equivalent sets with different project names so participants see an unfamiliar path in each app. Use a real, read-only UNC share for the separate network trial.

Within each experience group, rotate through Velocity → Explorer → RustyFiles, Explorer → RustyFiles → Velocity, and RustyFiles → Velocity → Explorer. Assign one order per person before each round of three. Run a separate setup trial with an approved release candidate and a clean snapshot when one is available.

## Tasks to read aloud

1. “Find the project report in the main project folder. Show its parent, sort by date, preview the older notes, and return to the selected report.” Stop the clock at the selected main report. Record the exact file chosen on each attempt.
2. “Copy the supplied text file into Sibling. Check the copy, undo it if the app supports that, and confirm what’s left in each folder.” Use a fresh synthetic file per trial. Record any extra files, unintended changes, or need to fall back to another app.
3. In Velocity only, ask the participant to find a note by a remembered phrase, then with a paraphrase using Related. Use notes with plausible distractors. Record the rank of the intended note and any wrong opens. Give each search mode an equivalent note to avoid showing the same answer twice.
4. In Velocity only, seed a burst of dummy downloads. Ask the participant to keep one, dismiss one and choose Unsure for one. Record misclicks, dismissals and whether they can explain when the reminder will appear. Reset the inbox after each session.

Stop timing at five minutes if a task is unfinished. Let the participant finish or skip it after recording the timeout. Record prompts and interventions without coaching during the timed portion.

## Results sheet

Use one row per attempt with these columns.

~~~csv
participant_id,experience,app,app_version,order,fixture,task,elapsed_seconds,outcome,wrong_opens,wrong_file_changes,first_correct_rank,final_focus,moderator_help,observations
~~~

Report completion counts, raw times, median completion time, wrong opens and unintended file changes for each task and app. Keep timeouts and unsupported operations visible. For Related, count how often it found a note the participant missed with exact search. Keep automatic expiry behind the roadmap gate until the reminder pilot has evidence about accidental choices.

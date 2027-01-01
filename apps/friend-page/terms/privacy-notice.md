# Batonly Privacy notice

Last changed: {{release.last_changed}}

This notice is for people who share an agent with the Batonly app, for friends who use one through a link, and for visitors to batonly.ai.

## Who we are

Rehatch Inc, a company based in Alberta, Canada, runs Batonly, its relay, batonly.ai and the beta, and is responsible for what this notice describes. It is called "Batonly" below.

The person responsible for privacy is the Privacy Officer, Rehatch Inc: privacy@batonly.ai, or by post at 2204 2nd Street SW, Ste M112 PMB 1074, Calgary, AB T2S 3C3, Canada.

## The short version

- Batonly is built so that it cannot read your cards, their results or your files.
- You need no account. A friend who uses a link gives no name and no email.
- No advertising, no cookies, no trackers, and nothing is sold.
- The app sends usage counts only if you say yes.

## What Batonly cannot see

Cards, results and files travel locked between a friend's device and the owner's computer. Batonly's relay carries them and is built so that it cannot open them. It does not see what a card says, what comes back, the name or contents of a file, the names of agents or skills, or any AI key. AI keys stay on the owner's computer.

## What Batonly's relay sees and keeps

The relay can see which device talks to which, when, from which internet address, whether a device joined from a web page, how large a message is, and roughly what kind of message it is, for example a task, an answer or an invite link. A device is known by a key, not by a name. These details are personal information even without a name. The relay keeps:

- a message that waits because one side is offline: until it is delivered or runs out, at most {{relay.waiting_message_max_days}} days;
- a file: at most {{relay.file_max_days}} days;
- a record of connections (device, internet address, times): at most {{relay.connection_record_max_days}} days;
- records that a message was passed on or ran out, without its content: at most {{relay.passed_on_record_max_days}} days;
- a record of a browser that joined by a link: until {{relay.browser_record_after_last_use_days}} days after it was last used, or {{relay.browser_never_allowed_days}} days if it was never let in;
- a record of a computer with the Batonly app (a key, not a name): until {{relay.app_device_record_after_last_connect_months}} months after that computer last connected. If it connects again later, it is simply registered again with the same key. To have the record removed sooner, write to the Privacy Officer.

Safety copies of the relay are made each night. They hold the waiting messages and these records, but no file contents and no record of connections. They are marked for deletion after {{relay.safety_copy_days}} days and are usually gone within 5, so those can last that much longer.

The relay's own running log holds no device keys, no internet addresses and nothing of what a message says.

**When something is kept longer.** Batonly keeps single records past these times only when it must: to answer a request you made about your data, until it is settled; to follow a valid legal order to keep records; or to look into a security problem or a report of misuse. It keeps only what is needed, apart from the rest, and deletes it when the reason ends. Batonly also keeps a list of devices it has blocked for misuse, as long as the block lasts; a log of misuse reports and of requests from authorities, for 2 years; a log of privacy requests, for 24 months; and a record of security problems that touched personal information, for 5 years. That record says what happened, not what your data said.

## Other companies, and other countries

- **Cloudflare** carries the connections to Batonly and serves its pages. It sees internet addresses and the same travel details as the relay, but not what a card says. It may keep its own records.
- **Amazon Web Services** stores waiting files and the safety copies, in Canada. The files stay locked there.
- **Updates.** When the app looks for or downloads an update, it asks Batonly's own address first, through Cloudflare, and then GitHub, which holds the files. Both see your internet address. When you download an update, its file name also shows the version and the kind of computer. Nothing else about you goes with that request.
- Cloudflare and GitHub are companies in the United States and work from many countries. So internet addresses and travel details may be handled outside Canada and outside the country you live in, where the courts and authorities of that country may be able to see them. You can ask the Privacy Officer how Batonly uses companies outside Canada. The European Union and the United Kingdom treat Canada's privacy law for businesses as giving proper protection.
- **AI and search companies.** To do a card, the owner's agent sends it to an AI company, and may send search words to a search service, through accounts the owner set up. Where Batonly sets it up, these are OpenRouter and Tavily. They get what the card says, may keep it, and have their own privacy rules. This goes from the owner's computer straight to them, not through Batonly, and Batonly promises nothing in their name.

## What stays on your own device

- **A friend's browser:** your cards and their results, for 30 days. "Forget this browser" removes them at once.
- **An owner's computer:** the Batonly app keeps each friend's card and its result there for 30 days, and the agent's history of the work. The app is built to erase its own copy of a friend's when that friend's access ends: when the owner removes them, when they use "Forget this browser", or after 90 days without a card. The app cannot erase what the owner's agent program keeps for itself. OpenClaw keeps a stored copy of a deleted conversation, which can hold everything the friend wrote, until OpenClaw itself clears it; Hermes may keep records of its own too. These stay on the owner's computer. The owner can read a friend's cards and could keep a copy. The computer also keeps the owner's keys, settings and the date they accepted the Beta Terms. None of this is sent to Rehatch Inc.

## Usage counts in the app

Batonly can send a few usage counts that carry no name and no account, so we can see how the beta is used. It is off unless you say yes, once, when Batonly first asks. You can turn it off or on at any time in Settings, and get a new random number it uses.

What is sent, and nothing else:

- that Batonly opened, that an update was installed, that sharing was still on when Batonly started a week or more after your yes, and a short code if Batonly crashed;
- a random number made for this install, the Batonly version, the kind of computer (Mac, Windows or Linux) and the time. The number links these counts to each other. It is not made from your name, account or computer.

Never sent: your tasks or files, the names of your agents, devices or the people you pair with, folder paths, or anything else about what you share.

The counts go to Batonly's own server, not to an analytics company. The connection passes through Cloudflare, which sees your internet address and what is sent, the random number included, and may keep its own records. Batonly's server sees your internet address when the counts arrive and does not store it. Single events are deleted after 90 days; daily totals without the random number are kept.

In Settings, "What was sent" lists the last 100 events Batonly tried to send, exactly as they were sent. Saying no, or resetting the random number, deletes that list and the number from your computer.

## These pages

- The friend's page, the two terms pages, this notice and the rest of batonly.ai set no cookies, show no advertising and load nothing from other companies.
- Once a day Batonly notes how many times the home page, the download page and each short link were asked for. These are totals only, with no single visitor in them. We keep them for 12 months. Cloudflare handles the usual details of a visit (internet address, page, kind of browser, time) to deliver and protect the pages, and keeps them under its own privacy rules. Batonly can see traffic totals for about 31 days, with no single visitor in them.
- An invite link carries its details after the "#". Browsers never send that part to any server.
- The pages follow nobody across other sites, so a "Do Not Track" or Global Privacy Control signal changes nothing they do. Batonly treats such a signal as a request not to sell or share your data, which it does not do anyway.
- If a page on batonly.ai fails to load, your browser may report it to Cloudflare, which hosts the site.

## Email you send us

If you email hello@batonly.ai, a person reads it, and we keep your email address and message to answer you and fix problems. We delete them within 12 months, or sooner if you ask us at privacy@batonly.ai.

## What Batonly uses it for, and why it may

- To carry your messages and run the service you use. That is needed to give you what you asked for.
- To keep the service working and to stop misuse. Batonly needs that to run the service safely.
- The usage counts, only because you said yes.

Nothing is sold, and nothing is shared for advertising.

## Your choices and your rights

- A friend can use "Forget this browser". The relay's record of that browser then runs out as listed above.
- An owner can remove a friend, turn sharing off, or choose "Take sharing off this computer".
- Anyone can turn the usage counts off in Settings.
- You can ask what Batonly holds about you or your device, ask for a copy, ask for it to be corrected or deleted, or ask Batonly to stop or limit its use of it. Write to the Privacy Officer at privacy@batonly.ai. The Privacy Officer answers within 30 days. The relay knows a device only by its key, so Batonly may ask you to show that the request comes from that device. Batonly does not treat you differently for asking.
- If you are not satisfied with the answer, you can complain to the Information and Privacy Commissioner of Alberta, to the Privacy Commissioner of Canada, or to the privacy authority where you live.

## Security problems and requests from authorities

- If a security problem touches your data and could do you real harm, Batonly tells you as soon as it can, and reports it to the authorities the law names.
- Batonly gives data to authorities only when the law requires it and after checking the request. All it could give is the travel details above, for the times above. It cannot give what a card says.
- To report a security problem: security@batonly.ai

## Children

A child may use Batonly when their parent or guardian invites them. The parent can see what the child sends. It goes to an AI company to do the work, and a search service may get parts of it. To ask for a child's information to be deleted, write to privacy@batonly.ai.

## Changes

If this notice changes, the date at the top changes. If Batonly starts to collect more, or to use it for something new, the app or the friend's page says so first.

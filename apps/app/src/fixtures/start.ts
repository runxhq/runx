/* Sample cards for the Start sheet, for the fixtures alone: what each skill would publish about the loop it ships.
   runx's skills view carries no card yet, so these stand where a package's own card will. Every line here is sample
   copy for a design round, never a statement of what a shipped skill does. */
import type { StartCard } from "../runx/views.js";
import appointments from "./start/appointments.webp";
import errands from "./start/errands.webp";
import outreach from "./start/outreach.webp";
import socials from "./start/socials.webp";

export const START_CARDS: readonly StartCard[] = [
  {
    calls: "runx/cold-outreach", title: "Outreach", image: outreach,
    promise: "Finds the right people and writes each one an email worth answering.",
    does: [
      "Works through your lead list each weekday morning, a few people at a time.",
      "Reads up on each company and opens with a fact about theirs.",
      "Checks each contact is one you may write to, and holds any it can't verify.",
      "Follows up once on a quiet thread, and stops the moment someone replies.",
    ],
    asks: "Every email waits for your yes. You read the exact words before they go.",
    needs: ["A mailbox to send from", "A list of leads"],
  },
  {
    calls: "runx/appointments", title: "Appointments", image: appointments,
    promise: "Books the meetings and reservations you ask for, around your calendar.",
    does: [
      "Reads your calendar and finds the times that work for everyone.",
      "Works the booking page, or writes to the other side, to hold a slot.",
      "Moves or cancels when plans change, and tells everyone it touched.",
      "Reminds you the evening before, with what you need to bring.",
    ],
    asks: "It shows you the exact slot, and any cost, before it confirms.",
    needs: ["Your calendar", "A browser of its own"],
  },
  {
    calls: "runx/socials", title: "Socials", image: socials,
    promise: "Keeps your accounts active in your voice, and answers the people who matter.",
    does: [
      "Reads your mentions and finds the conversations worth joining.",
      "Drafts posts and replies in the voice it has learned from you.",
      "Lines up the week's posts from what you shipped and wrote.",
      "Tidies each account: stale drafts, old pins, threads left unanswered.",
    ],
    asks: "Every post and reply waits for your yes, exactly as it will appear.",
    needs: ["Your X account", "Your Reddit account"],
  },
  {
    calls: "runx/web-errands", title: "Web errands", image: errands,
    promise: "Does the website chores you would otherwise do by hand.",
    does: [
      "Opens the site in a browser of its own and works it as you would.",
      "Fills the forms, fetches the invoices and checks on the orders.",
      "Brings back what it found, as a file or a line in your day.",
      "Stops at every sign-in, payment and send, with the page as it stands.",
    ],
    asks: "Anything that types your details, signs in or pays is held for you.",
    needs: ["A browser of its own"],
  },
];

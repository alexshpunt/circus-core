// Finds the limit of a decision model that nobody measured, when the user chooses it. It asks about the records of a shop
// that does not exist, so no text of the user goes out for this.
import { type Decide, type Measured, score } from "./judge.ts";

type Case = { message: string; reply?: string; helps: string[]; can?: string[] };

/** As many as for the model that changes its answers the most, see judge.ts. */
const ORDERS = 3;
const STEPS = Array.from({ length: 19 }, (_, at) => (at + 1) / 20);
/** A model below this does not understand the question, and an agent would get mostly wrong records. */
const WORST = 0.6;

export const RECORDS: Record<string, string> = {
  retry: "Decision: the payment service retries a failed charge twice, because the bank drops about 1% of the requests",
  double: "Lesson: on 3 March customers paid twice, because the retry had no idempotency key. Each charge has one since then",
  bank: "The contract with the bank ends in June, and Ada talks with them about a new price",
  refund: "A refund goes back to the same card and takes up to five days",
  lamp: "The lamp L40 needs a driver with 700 mA. With 1000 mA it gets too hot and turns off after an hour",
  glass: "The glass of the lamp L40 comes from Murano since 2024",
  wood: "Oak for the lamp bases comes from a family company in Slovenia",
  price: "Decision: prices are shown with tax in Europe and without tax in the United States",
  sale: "The winter sale of 2025 brought 18% more orders but less profit than a normal month",
  search: "The search of the shop runs on PostgreSQL. Elasticsearch was removed, because it needed too much memory",
  deploy: "A new version goes out on Tuesday and Thursday. Nobody deploys on a Friday after the failure of last May",
  rollback: "To go back to the former version of the shop, run ship back in the folder deploy. It takes two minutes",
  database: "The database moved to a larger server in November, and slow orders went from 900 ms to 80 ms",
  backup: "A backup of the database is made each night at 2:00 and is kept for 30 days",
  login: "Customers log in with a link in an email. Passwords were removed after the leak of 2023",
  email: "Emails to customers go through Postmark. Gmail put those of the former service into spam",
  newsletter: "The newsletter goes out on the first Monday of the month and has one story about a craftsman",
  ada: "Ada leads the shop team. She is on leave until 12 January, and Tom decides for her",
  tom: "Tom prefers short messages and answers in the morning",
  office: "The office moved to the old harbor. The door code is in the calendar of Tom",
  photo: "Photos of products are taken in daylight on a grey wall, 3000 pixels wide",
  black: "Decision: the shop has no dark mode, because the photos look wrong on black",
  font: "The logo uses the font Recoleta, and all other texts use Inter",
  returns: "9% of the lamps come back. The most frequent reason is a wrong color of the light",
  warm: "Customers who choose between 2700 K and 3000 K see a photo of the same room with both, since returns were too high",
  ship: "Parcels to Norway wait a week at customs if the invoice has no number of the goods",
  box: "The new box is made of pressed paper and survived a fall from two meters",
  coffee: "The coffee machine in the kitchen needs new filters each month",
  party: "The team had its summer party at the lake and played volleyball",
  hiring: "Two people applied for the job in support, and the talks are in February",
  tests: "The tests of the checkout use the test card 4000 0000 0000 0002, which the bank always refuses",
  currency: "Amounts are stored in cents as whole numbers, because rounding lost money in 2022",
};

export const CASES: Case[] = [
  { message: "Why does the payment service try again when a charge fails?", helps: ["retry"], can: ["double", "tests"] },
  { message: "A customer says that we took the money two times. Did this happen before?", helps: ["double"], can: ["retry", "refund"] },
  { message: "the L40 turns itself off after a while, what can it be", helps: ["lamp"], can: ["returns"] },
  { message: "Add a dark theme to the product page", helps: ["black"], can: ["photo"] },
  { message: "Сделай поиск по товарам быстрее, может поставить Elasticsearch?", helps: ["search"], can: ["database"] },
  { message: "It's Friday and the new checkout is ready. Ship it?", helps: ["deploy"], can: ["rollback", "ada"] },
  { message: "yes, do that", reply: "The new version breaks the checkout. Shall I go back to the former version?", helps: ["rollback"], can: ["deploy"] },
  { message: "Who can approve the new prices this week, Ada?", helps: ["ada"], can: ["price", "tom", "bank"] },
  { message: "How can we get fewer lamps back from customers?", helps: ["returns", "warm"], can: ["lamp", "box", "refund"] },
  { message: "Write a field for the total of an order and show it to a customer in Texas", helps: ["currency", "price"] },
  { message: "Rename the variable i to index in this loop", helps: [] },
  { message: "Our mails land in spam again, and a parcel to Oslo is stuck. Look into both", helps: ["email", "ship"], can: ["login", "newsletter"] },
];

const records = Object.entries(RECORDS).map(([id, summary]) => ({ id, summary }));

/** The limit that finds the most records with the fewest wrong ones. Fails if the model cannot tell them apart. */
export async function measure(decide: Decide, signal: AbortSignal): Promise<Measured> {
  const judged: { score: number; isRight: boolean }[] = [];
  // One after the other, because a new account often has a low limit of requests.
  for (const { message, reply = "", helps, can = [] } of CASES) {
    for (const { id, score: value } of await score(decide, ORDERS, { message, reply, records }, signal)) {
      // People do not agree on these either.
      if (!can.includes(String(id))) judged.push({ score: value, isRight: helps.includes(String(id)) });
    }
  }
  const wanted = CASES.reduce((sum, { helps }) => sum + helps.length, 0);
  const rated = STEPS.map((limit) => ({ limit, quality: rate(judged.filter(({ score }) => score >= limit), wanted) }));
  const best = Math.max(...rated.map(({ quality }) => quality));
  if (best < WORST) throw new Error("the model picked mostly wrong records in a test, so the memory cannot use it");
  // The middle of the best ones is the farthest from both mistakes.
  const good = rated.filter(({ quality }) => quality === best);
  return { limit: good[Math.floor(good.length / 2)].limit, orders: ORDERS };
}

/** From 0 to 1: the F1 score, which counts a wrong record as much as a lost one. */
function rate(picked: { isRight: boolean }[], wanted: number) {
  return (2 * picked.filter(({ isRight }) => isRight).length) / (picked.length + wanted);
}

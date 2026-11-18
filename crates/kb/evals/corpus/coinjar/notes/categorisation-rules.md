# Categorisation rules

How incoming transactions get a category without manual work.

- Rules match on counterparty name, IBAN and amount range, first match
  wins.
- CJ-RULE-12: card payments at the big supermarket chains go to
  "Groceries", unless the amount is over 150 EUR (then it is probably the
  monthly stock-up plus household goods, split by hand).
- CJ-RULE-19: anything at a restaurant, cafe or delivery service goes to
  "Eating out".
- Unmatched transactions land in "Inbox" and show a badge until someone
  files them.

Idea: learn new rules from the last fifty manual corrections.

use crate::model::*;
use chrono::{Datelike, NaiveDate};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Opening,
    Charge,
    Settlement,
    CancelCharge,
    CancelSettlement,
}

struct Item {
    kind: Kind,
    date: Option<NaiveDate>,
    source: Location,
    memo: String,
    amount: i64,
    left: i64,
    settlement_months: BTreeSet<i32>,
    notes: Vec<String>,
    difference_pair: Option<usize>,
    uncertain: bool,
}

impl Item {
    fn new(
        kind: Kind,
        date: Option<NaiveDate>,
        source: Location,
        memo: String,
        amount: i64,
    ) -> Self {
        Self {
            kind,
            date,
            source,
            memo,
            amount,
            left: amount,
            settlement_months: BTreeSet::new(),
            notes: vec![],
            difference_pair: None,
            uncertain: false,
        }
    }

    fn month(&self) -> Option<i32> {
        self.date.map(month_index)
    }

    fn posting_reference(&self) -> PostingReference {
        PostingReference {
            source: self.source,
            date: self.date,
        }
    }

    fn reference(&self) -> String {
        let book = if self.kind == Kind::Opening {
            "초기이월"
        } else {
            "원장"
        };
        format!("{} {}행", book, self.source.row)
    }

    fn evidence(&self) -> Evidence {
        Evidence {
            source: self.source,
            opening: self.kind == Kind::Opening,
            date: self.date,
            memo: self.memo.clone(),
            amount: self.amount,
            remaining: self.left,
            note: if self.notes.is_empty() {
                match self.kind {
                    Kind::Opening => "기초이월 남음",
                    Kind::Charge => "발생 잔액",
                    Kind::Settlement => "정산 대상 확인",
                    _ => "취소 원거래 확인",
                }
                .to_owned()
            } else {
                self.notes.join(" / ")
            },
        }
    }
}

fn postings(vendor: &Vendor) -> Vec<Item> {
    let mut items = Vec::with_capacity(vendor.transactions.len() + 1);
    if vendor.opening != 0 {
        items.push(Item::new(
            Kind::Opening,
            None,
            vendor.opening_source.unwrap(),
            "전기이월".into(),
            vendor.opening,
        ));
    }
    for tx in &vendor.transactions {
        let (accrued, settled) = if vendor.account.debit_normal() {
            (tx.debit, tx.credit)
        } else {
            (tx.credit, tx.debit)
        };
        for (amount, regular, reversal) in [
            (accrued, Kind::Charge, Kind::CancelCharge),
            (-settled, Kind::CancelSettlement, Kind::Settlement),
        ] {
            if amount != 0 {
                items.push(Item::new(
                    if amount > 0 { regular } else { reversal },
                    Some(tx.date),
                    tx.source,
                    tx.memo.clone(),
                    amount,
                ));
            }
        }
    }
    items
}

fn pair(items: &mut [Item], a: usize, b: usize, quantity: i64, reason: &str) {
    let delta = items[a].left.signum() * quantity;
    debug_assert_eq!(items[b].left.signum(), -items[a].left.signum());
    debug_assert!(quantity <= items[a].left.abs() && quantity <= items[b].left.abs());
    let a_ref = items[a].reference();
    let b_ref = items[b].reference();
    items[a].left -= delta;
    items[b].left += delta;
    items[a].notes.push(format!("{reason} · {b_ref}"));
    items[b].notes.push(format!("{reason} · {a_ref}"));
    if items[a].kind == Kind::Charge && items[b].kind == Kind::Settlement {
        let month = items[b].month().unwrap();
        items[a].settlement_months.insert(month);
    }
}

fn description_key(memo: &str) -> String {
    // Some exports use a negative quantity in the cancellation description.
    let chars: Vec<_> = memo.chars().filter(|c| !c.is_whitespace()).collect();
    chars
        .iter()
        .enumerate()
        .filter_map(|(i, ch)| {
            if *ch == '-' {
                let suffix: Vec<_> = chars[i + 1..]
                    .iter()
                    .copied()
                    .skip_while(|c| c.is_ascii_digit() || matches!(c, ',' | '.'))
                    .take(1)
                    .collect();
                if suffix.first().is_some_and(|c| matches!(c, 'x' | 'X' | '×')) {
                    return None;
                }
            }
            Some(ch)
        })
        .collect()
}

fn match_cancellations(items: &mut [Item]) {
    for i in 0..items.len() {
        let original = match items[i].kind {
            Kind::CancelCharge => Kind::Charge,
            Kind::CancelSettlement => Kind::Settlement,
            _ => continue,
        };
        let normalized = description_key(&items[i].memo);
        if let Some(j) = (0..i).rev().find(|j| {
            items[*j].kind == original
                && items[*j].left == -items[i].left
                && description_key(&items[*j].memo) == normalized
        }) {
            let quantity = items[i].left.abs();
            pair(items, j, i, quantity, "취소 대응");
        }
    }
}

fn match_amounts(items: &mut [Item], charges: &[usize], settlements: &[usize]) {
    for &s in settlements {
        let candidates: Vec<_> = charges
            .iter()
            .copied()
            .filter(|&i| items[i].left == -items[s].left && items[i].date <= items[s].date)
            .collect();
        if let Some(i) = candidates
            .iter()
            .copied()
            .max_by_key(|&i| (items[i].date, i))
        {
            if candidates
                .iter()
                .any(|&j| items[j].month() != items[i].month())
            {
                for j in candidates {
                    items[j].uncertain = true;
                }
            }
            let quantity = items[i].left;
            pair(items, i, s, quantity, "동일액 정산");
        }
    }
}

fn month_groups(items: &[Item], indexes: &[usize]) -> BTreeMap<i32, Vec<usize>> {
    let mut groups: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    for &i in indexes {
        if items[i].left != 0
            && let Some(month) = items[i].month()
        {
            groups.entry(month).or_default().push(i);
        }
    }
    groups
}

fn sum(items: &[Item], indexes: &[usize]) -> i64 {
    indexes.iter().map(|&i| items[i].left).sum()
}

fn match_opening_batch(items: &mut [Item], charges: &[usize], settlements: &[usize]) {
    let Some(opening) = charges
        .iter()
        .copied()
        .find(|&i| items[i].date.is_none() && items[i].left > 0)
    else {
        return;
    };
    let paid = month_groups(items, settlements);
    let eligible: Vec<_> = paid
        .iter()
        .filter_map(|(&month, group)| {
            let competing = charges
                .iter()
                .any(|&i| items[i].left > 0 && items[i].month().is_some_and(|m| m <= month));
            (!competing && -sum(items, group) == items[opening].left).then_some(group)
        })
        .collect();
    if let [group] = eligible.as_slice() {
        for &s in group.iter() {
            let amount = -items[s].left;
            pair(items, opening, s, amount, "기초이월 묶음 정산");
        }
    }
}

fn match_months(items: &mut [Item], charges: &[usize], settlements: &[usize]) {
    let issued = month_groups(items, charges);
    let paid = month_groups(items, settlements);
    for (&issue_month, issue_group) in &issued {
        let amount = sum(items, issue_group);
        let candidates: Vec<_> = paid
            .iter()
            .filter_map(|(&paid_month, paid_group)| {
                let competing = issued
                    .iter()
                    .filter(|(month, group)| **month <= paid_month && sum(items, group) == amount)
                    .count();
                (paid_month >= issue_month && -sum(items, paid_group) == amount && competing == 1)
                    .then_some((paid_month, paid_group))
            })
            .collect();
        if let [(paid_month, paid_group)] = candidates.as_slice() {
            for &i in issue_group {
                items[i].left = 0;
                items[i].settlement_months.insert(*paid_month);
                items[i].notes.push(format!(
                    "{}월 묶음 정산 · 합계 {amount}원",
                    paid_month % 12 + 1
                ));
            }
            for &s in paid_group.iter() {
                items[s].left = 0;
                items[s].notes.push(format!(
                    "{}월 발생분 묶음 정산 · 합계 {amount}원",
                    issue_month % 12 + 1
                ));
            }
        }
    }
}

fn match_truncations(
    items: &mut [Item],
    charges: &[usize],
    settlements: &[usize],
) -> Vec<(Vec<usize>, usize, Truncation)> {
    let eligible: Vec<_> = charges
        .iter()
        .copied()
        .filter(|&i| items[i].left == items[i].amount && !items[i].uncertain)
        .collect();
    let mut by_payment = BTreeMap::<i64, Vec<Vec<usize>>>::new();
    let groups = month_groups(items, charges);
    for group in
        eligible
            .iter()
            .map(|&i| vec![i])
            .chain(groups.into_values().filter(|group| {
                group.len() > 1 && group.iter().all(|i| eligible.binary_search(i).is_ok())
            }))
    {
        let accrued = sum(items, &group);
        let difference = accrued % 1000;
        if difference != 0 && accrued >= 1000 {
            by_payment
                .entry(accrued - difference)
                .or_default()
                .push(group);
        }
    }

    let mut proposals = Vec::new();
    let mut occurrences = vec![0usize; items.len()];
    for &payment in settlements {
        let paid = -items[payment].left;
        let Some(groups) = by_payment.get(&paid) else {
            continue;
        };
        let mut candidates = groups
            .iter()
            .filter(|group| group.iter().all(|&i| items[i].date <= items[payment].date));
        if let Some(group) = candidates.next() {
            let other = candidates.next();
            // A charge that could explain multiple payments must stay open for review.
            for &i in group
                .iter()
                .chain(other.into_iter().flatten())
                .chain(candidates.flatten())
            {
                occurrences[i] += 1;
            }
            if other.is_none() {
                proposals.push((group, payment));
            }
        }
    }

    let mut matched = Vec::new();
    for (group, payment) in proposals {
        if group.iter().any(|&i| occurrences[i] != 1) {
            continue;
        }
        let truncation = Truncation {
            accrued: sum(items, group),
            paid: -items[payment].left,
            charges: group
                .iter()
                .map(|&i| items[i].posting_reference())
                .collect(),
            payment: items[payment].posting_reference(),
        };
        // A separate payment of the remainder can explain the difference without truncation.
        if settlements.iter().any(|&i| {
            items[i].date >= items[payment].date && items[i].left == -truncation.difference()
        }) {
            continue;
        }
        for &charge in group {
            let amount = items[charge].left.min(-items[payment].left);
            if amount > 0 {
                pair(items, charge, payment, amount, "천 원 미만 절사 차액 확인");
            }
        }
        matched.push((group.clone(), payment, truncation));
    }
    matched
}

fn card_ledger(name: &str) -> bool {
    let name: String = name.chars().filter(|c| !c.is_whitespace()).collect();
    let name = name.trim_start_matches("(주)").trim_start_matches('㈜');
    let label = name.split(['(', '[']).next().unwrap_or(name);
    label.ends_with("체크카드")
        || label.ends_with("신용카드")
        || name.ends_with("카드(지출)")
        || matches!(
            label,
            "BC카드"
                | "비씨카드"
                | "국민카드"
                | "KB국민카드"
                | "농협카드"
                | "NH농협카드"
                | "신한카드"
                | "삼성카드"
                | "롯데카드"
                | "현대카드"
                | "우리카드"
                | "하나카드"
                | "씨티카드"
                | "기업카드"
                | "수협카드"
        )
}

fn match_single_difference(items: &mut [Item], charges: &[usize], settlements: &[usize]) {
    let left: Vec<_> = charges
        .iter()
        .filter(|&&i| items[i].left > 0)
        .copied()
        .collect();
    let paid: Vec<_> = settlements
        .iter()
        .filter(|&&i| items[i].left < 0)
        .copied()
        .collect();
    if let ([i], [s]) = (left.as_slice(), paid.as_slice())
        && items[*i].date <= items[*s].date
    {
        let amount = items[*i].left.min(-items[*s].left);
        pair(items, *i, *s, amount, "정산액 차이");
        items[*i].difference_pair = Some(*s);
        items[*s].difference_pair = Some(*i);
    }
}

fn two_months_recur(items: &[Item], previous: i32) -> bool {
    let history: Vec<_> = items
        .iter()
        .filter(|i| {
            i.kind == Kind::Charge
                && i.month().is_some_and(|m| m < previous)
                && !i.settlement_months.is_empty()
        })
        .collect();
    history.iter().all(|i| {
        i.settlement_months.len() == 1 && i.settlement_months.contains(&(i.month().unwrap() + 2))
    }) && history
        .iter()
        .filter_map(|i| i.month())
        .collect::<BTreeSet<_>>()
        .len()
        >= 2
}

fn classify(
    items: &[Item],
    open: &[&Item],
    balance: i64,
    opening: i64,
    end: NaiveDate,
) -> (Category, String) {
    let current = month_index(end);
    let previous = current - 1;
    if open.iter().all(|i| i.kind == Kind::Opening)
        && balance == opening
        && !open.iter().any(|i| i.uncertain)
    {
        return (Category::Opening, "기초이월 전액이 남았습니다.".into());
    }
    let charges_only = open
        .iter()
        .all(|i| i.kind == Kind::Charge && i.left > 0 && !i.uncertain);
    let months: BTreeSet<_> = open.iter().filter_map(|i| i.month()).collect();
    if charges_only && months == BTreeSet::from([current]) {
        return (
            Category::Recent,
            format!("{}월 발생분만 남았습니다.", end.month()),
        );
    }
    let current_charges = items.iter().any(|i| {
        i.kind == Kind::Charge
            && i.month() == Some(current)
            && (i.left > 0 || !i.settlement_months.is_empty())
    });
    let two_months = months == BTreeSet::from([current, previous]);
    let previous_only = months == BTreeSet::from([previous]) && !current_charges;
    if charges_only && (two_months || previous_only) {
        if two_months_recur(items, previous) {
            let reason = if previous_only {
                "마감월 신규 발생이 없고 두 달 뒤 정산이 반복됐습니다."
            } else {
                "최근 두 달 발생분이 남았고 두 달 뒤 정산이 반복됐습니다."
            };
            return (Category::TwoMonths, reason.into());
        }
        return (
            Category::Review,
            "최근 발생분이 남았고 두 달 뒤 정산 이력을 확인해야 합니다.".into(),
        );
    }

    let reason = if balance < 0 {
        "음수 잔액입니다. 초과 정산을 확인하세요."
    } else if open.iter().any(|i| i.uncertain) {
        "같은 금액의 거래가 여러 달에 있어 정산 연결을 확인해야 합니다."
    } else if open
        .iter()
        .any(|i| matches!(i.kind, Kind::CancelCharge | Kind::CancelSettlement))
    {
        "취소 전표의 원거래를 확인해야 합니다."
    } else if open.iter().any(|i| i.kind == Kind::Settlement) {
        "정산 대상이나 금액을 확인해야 합니다."
    } else if open.iter().any(|i| i.kind == Kind::Opening) {
        "기초이월 일부 또는 기초이월과 다른 잔액이 함께 남았습니다."
    } else if open
        .iter()
        .any(|i| i.difference_pair.is_some() && i.month().is_some_and(|m| m < current))
    {
        "이전 거래의 정산 차이가 남았습니다."
    } else {
        "마감월 이전 발생분이 남았습니다."
    };
    (Category::Review, reason.into())
}

pub fn review(vendor: Vendor, end: NaiveDate) -> Option<ResultRow> {
    let mut items = postings(&vendor);
    let balance: i64 = items.iter().map(|i| i.left).sum();
    if balance == 0 {
        return None;
    }
    match_cancellations(&mut items);
    let charges: Vec<_> = (0..items.len())
        .filter(|&i| matches!(items[i].kind, Kind::Opening | Kind::Charge) && items[i].left > 0)
        .collect();
    let settlements: Vec<_> = (0..items.len())
        .filter(|&i| items[i].kind == Kind::Settlement && items[i].left < 0)
        .collect();
    match_amounts(&mut items, &charges, &settlements);
    match_opening_batch(&mut items, &charges, &settlements);
    match_months(&mut items, &charges, &settlements);
    let truncations = if card_ledger(&vendor.name) {
        Vec::new()
    } else {
        match_truncations(&mut items, &charges, &settlements)
    };
    match_single_difference(&mut items, &charges, &settlements);
    let truncations: Vec<_> = truncations
        .into_iter()
        .filter(|(group, _, entry)| sum(&items, group) == entry.difference())
        .collect();

    let remaining: BTreeSet<_> = (0..items.len()).filter(|&i| items[i].left != 0).collect();
    let open: Vec<_> = remaining.iter().map(|&i| &items[i]).collect();
    let (mut category, mut reason) = classify(&items, &open, balance, vendor.opening, end);
    if !truncations.is_empty() {
        if category == Category::Review {
            reason = format!("절사 차액 확인 · {reason}");
        } else {
            reason = "천 원 미만 절사 차액이 남았는지 확인하세요.".into();
        }
        category = Category::Review;
    }
    let current = month_index(end);
    let mut buckets = [0; 4];
    for i in &open {
        let bucket = match i.month() {
            None => 0,
            Some(m) if m < current - 1 => 1,
            Some(m) if m == current - 1 => 2,
            Some(_) => 3,
        };
        buckets[bucket] += i.left;
    }
    debug_assert_eq!(buckets.iter().sum::<i64>(), balance);
    let evidence = remaining
        .iter()
        .copied()
        .chain(remaining.iter().filter_map(|&i| items[i].difference_pair))
        .chain(
            truncations
                .iter()
                .flat_map(|(group, payment, _)| group.iter().copied().chain([*payment])),
        )
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|i| items[i].evidence())
        .collect();
    Some(ResultRow {
        vendor,
        category,
        balance,
        buckets,
        reason,
        evidence,
        truncations: truncations.into_iter().map(|(_, _, entry)| entry).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_multiple_truncations_alongside_a_new_unpaid_charge() {
        let vendor = receivable(
            0,
            &[
                (5, 3, 750_200),
                (5, 4, -750_000),
                (6, 2, 310_600),
                (6, 3, -310_000),
                (11, 6, 182_600),
            ],
        );
        let row = review(vendor, day(11, 30)).unwrap();
        assert_eq!(row.category, Category::Review);
        assert_eq!(row.balance, 183_400);
        assert_eq!(row.buckets, [0, 800, 0, 182_600]);
        assert_eq!(
            row.truncations
                .iter()
                .map(Truncation::difference)
                .collect::<Vec<_>>(),
            [200, 600]
        );
        assert_eq!(row.truncations[0].payment.date, Some(day(5, 4)));
    }

    #[test]
    fn finds_truncation_on_one_months_combined_payment() {
        let vendor = receivable(0, &[(9, 2, 270_150), (9, 12, 480_050), (10, 5, -750_000)]);
        let row = review(vendor, day(11, 30)).unwrap();
        let [entry] = row.truncations.as_slice() else {
            panic!("expected one payment");
        };
        assert_eq!(entry.charges.len(), 2);
        assert_eq!(entry.difference(), 200);
    }

    #[test]
    fn card_ledger_is_excluded_from_truncation_notices() {
        let mut vendor = receivable(0, &[(9, 2, 11_880), (9, 3, -11_000)]);
        vendor.name = "우리비씨체크카드".into();
        assert!(review(vendor, day(11, 30)).unwrap().truncations.is_empty());
    }

    #[test]
    fn skips_ambiguous_payments_and_differences_that_do_not_match_the_truncation() {
        for postings in [
            &[(8, 2, 750_200), (8, 5, 750_800), (9, 2, -750_000)][..],
            &[(8, 2, 750_200), (8, 5, -750_100)],
            &[(8, 2, 750_200), (8, 5, -749_000)],
            &[
                (8, 2, 750_200),
                (8, 5, -750_000),
                (9, 1, -200),
                (11, 2, 8_000),
            ],
        ] {
            assert!(
                review(receivable(0, postings), day(11, 30))
                    .unwrap()
                    .truncations
                    .is_empty()
            );
        }
    }

    fn day(m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, d).unwrap()
    }

    fn receivable(opening: i64, postings: &[(u32, u32, i64)]) -> Vendor {
        Vendor {
            account: Account {
                code: "108".into(),
                name: "외상매출금".into(),
                side: BalanceSide::Debit,
            },
            code: "000001".into(),
            name: "거래처".into(),
            opening,
            opening_source: Some(Location { sheet: 0, row: 7 }),
            transactions: postings
                .iter()
                .enumerate()
                .map(|(i, &(m, d, amount))| Transaction {
                    date: day(m, d),
                    memo: "물품대".into(),
                    debit: amount.max(0),
                    credit: (-amount).max(0),
                    source: Location {
                        sheet: 0,
                        row: i + 8,
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn equal_recent_settlement_keeps_the_old_difference() {
        let result = review(
            receivable(
                0,
                &[
                    (6, 30, 240100),
                    (7, 8, -240000),
                    (11, 4, 1320000),
                    (11, 4, -1320000),
                ],
            ),
            day(11, 30),
        )
        .unwrap();
        assert_eq!(result.category, Category::Review);
        assert_eq!(result.buckets, [0, 100, 0, 0]);
        assert_eq!(
            result
                .evidence
                .iter()
                .map(|e| (e.source.row, e.remaining))
                .collect::<Vec<_>>(),
            [(8, 100), (9, 0)]
        );
    }

    #[test]
    fn equal_recent_settlement_keeps_opening_balance() {
        let result = review(
            receivable(
                715_200,
                &[
                    (11, 3, 2_200_000),
                    (11, 4, -2_200_000),
                    (11, 10, 1_100_000),
                    (11, 11, -1_100_000),
                ],
            ),
            day(11, 30),
        )
        .unwrap();
        assert_eq!(result.category, Category::Opening);
        assert_eq!(result.buckets, [715_200, 0, 0, 0]);
    }

    #[test]
    fn previous_month_only_requires_recurring_two_month_settlement() {
        let consistent = [
            (7, 1, 100),
            (8, 1, 200),
            (9, 1, -100),
            (10, 1, 300),
            (10, 2, -200),
        ];
        let previous = review(receivable(0, &consistent), day(11, 30)).unwrap();
        assert_eq!(previous.category, Category::TwoMonths);
        assert_eq!(previous.buckets, [0, 0, 300, 0]);

        let sporadic = review(
            receivable(0, &[(9, 1, 100), (10, 1, 300), (10, 2, -100)]),
            day(11, 30),
        )
        .unwrap();
        assert_eq!(sporadic.category, Category::Review);

        let mut current = consistent.to_vec();
        current.push((11, 1, 400));
        assert_eq!(
            review(receivable(0, &current), day(11, 30))
                .unwrap()
                .category,
            Category::TwoMonths
        );

        current.push((11, 2, -400));
        assert_eq!(
            review(receivable(0, &current), day(11, 30))
                .unwrap()
                .category,
            Category::Review
        );
    }

    #[test]
    fn zero_is_excluded_and_older_month_is_retained() {
        assert!(review(receivable(0, &[(2, 1, 100), (3, 1, -100)]), day(11, 30)).is_none());
        let old = review(receivable(0, &[(9, 1, 100)]), day(12, 31)).unwrap();
        assert_eq!(old.category, Category::Review);
        assert_eq!(old.buckets, [0, 100, 0, 0]);
    }
}

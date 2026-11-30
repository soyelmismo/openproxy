use super::*;

#[test]
fn test_streak_calculation() {
    let days = vec![
        SigninDayItem {
            day_no: 1,
            points: 10,
            bonus_points: None,
            status: SigninDayStatus::Claimed as u8,
            is_today: false,
        },
        SigninDayItem {
            day_no: 2,
            points: 20,
            bonus_points: None,
            status: SigninDayStatus::Claimed as u8,
            is_today: false,
        },
        SigninDayItem {
            day_no: 3,
            points: 30,
            bonus_points: None,
            status: SigninDayStatus::Claimed as u8,
            is_today: true,
        },
        SigninDayItem {
            day_no: 4,
            points: 40,
            bonus_points: None,
            status: SigninDayStatus::Upcoming as u8,
            is_today: false,
        },
    ];
    assert_eq!(calculate_streak(&days), 3);
}

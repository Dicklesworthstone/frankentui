#![forbid(unsafe_code)]

//! BCP-47 regional formatting, CLDR 45 plural rules, Russian standalone months,
//! and configurable Arabic-Indic separator tests (bd-hv1k5.12 / bd-hv1k5.15).

use ftui_i18n::format::{
    Date, DateFormatStyle, DateTimeFormatter, NumberFormat, NumberFormatter, NumberStyle,
    NumberingSystem, Time, TimeFormatStyle,
};
use ftui_i18n::{PluralCategory, PluralRule};

#[test]
fn bcp47_regional_date_time_and_currency_distinctions() {
    let date = Date::from_ymd(2026, 12, 11).expect("valid date");
    let time = Time::from_hms(14, 30, 0).expect("valid time");

    // en-GB vs en-US: DD/MM/YYYY + GBP (£) + 24h vs MM/DD/YYYY + USD ($) + 12h.
    let dtf_gb = DateTimeFormatter::for_locale("en-GB").expect("en-GB dtf");
    let dtf_us = DateTimeFormatter::for_locale("en-US").expect("en-US dtf");
    assert_eq!(
        dtf_gb.format_date(&date, DateFormatStyle::Short),
        "11/12/2026"
    );
    assert_eq!(
        dtf_us.format_date(&date, DateFormatStyle::Short),
        "12/11/2026"
    );
    assert_eq!(
        dtf_gb.format_date(&date, DateFormatStyle::Long),
        "11 December 2026"
    );
    assert_eq!(
        dtf_us.format_date(&date, DateFormatStyle::Long),
        "December 11, 2026"
    );
    let time_gb = dtf_gb.format_time(&time, TimeFormatStyle::Short);
    let time_us = dtf_us.format_time(&time, TimeFormatStyle::Short);
    assert_eq!(time_gb, "14:30");
    assert!(time_us.contains("PM"), "en-US should be 12h: {time_us}");

    let cur_fmt = NumberFormat::new()
        .style(NumberStyle::Currency {
            code: None,
            symbol: None,
        })
        .fraction_digits(2, 2);
    let nf_gb = NumberFormatter::with_config("en-GB", cur_fmt).expect("en-GB nf");
    let nf_us = NumberFormatter::with_config("en-US", cur_fmt).expect("en-US nf");
    let gb_cur = nf_gb.format_float(1234.56).expect("gb cur");
    let us_cur = nf_us.format_float(1234.56).expect("us cur");
    assert!(
        gb_cur.contains('£'),
        "en-GB currency should use £: {gb_cur}"
    );
    assert!(
        us_cur.contains('$'),
        "en-US currency should use $: {us_cur}"
    );

    // es-MX vs es-ES: '.' decimal + ',' grouping + MXN '$' vs ',' decimal + '.' grouping + EUR '€'.
    let nf_es_mx = NumberFormatter::with_config("es-MX", cur_fmt).expect("es-MX nf");
    let nf_es_es = NumberFormatter::with_config("es-ES", cur_fmt).expect("es-ES nf");
    let mx_cur = nf_es_mx.format_float(1234.56).expect("mx cur");
    let es_cur = nf_es_es.format_float(1234.56).expect("es cur");
    assert!(
        mx_cur.contains('$') && mx_cur.contains("1,234.56"),
        "es-MX should use $ and 1,234.56: {mx_cur}"
    );
    assert!(
        es_cur.contains('€') && es_cur.contains("1.234,56"),
        "es-ES should use € and 1.234,56: {es_cur}"
    );

    // fr-CA: YYYY-MM-DD short date + CAD '$'.
    let dtf_fr_ca = DateTimeFormatter::for_locale("fr-CA").expect("fr-CA dtf");
    assert_eq!(
        dtf_fr_ca.format_date(&date, DateFormatStyle::Short),
        "2026-12-11"
    );
    let nf_fr_ca = NumberFormatter::with_config("fr-CA", cur_fmt).expect("fr-CA nf");
    let ca_cur = nf_fr_ca.format_float(1234.56).expect("fr-CA cur");
    assert!(
        ca_cur.contains('$'),
        "fr-CA currency should use $: {ca_cur}"
    );

    eprintln!(
        "{{\"scenario\":\"bcp47_regional\",\"seed\":0,\"mutations_verified\":6,\"pass\":true}}"
    );
}

#[test]
fn russian_standalone_nominative_vs_format_genitive_months() {
    let dtf_ru = DateTimeFormatter::for_locale("ru").expect("ru dtf");
    assert_eq!(dtf_ru.month_name_standalone(1), Some("январь"));
    assert_eq!(dtf_ru.month_name_standalone(12), Some("декабрь"));

    let jan = Date::from_ymd(2026, 1, 15).expect("valid date");
    let formatted = dtf_ru.format_date(&jan, DateFormatStyle::Long);
    assert!(
        formatted.contains("января"),
        "Russian formatted date must retain genitive case: {formatted}"
    );
    assert_ne!(dtf_ru.month_name_standalone(1), Some("января"));

    eprintln!(
        "{{\"scenario\":\"ru_standalone_months\",\"seed\":0,\"mutations_verified\":3,\"pass\":true}}"
    );
}

#[test]
fn arabic_indic_configurable_native_separators() {
    let nf_native = NumberFormatter::with_config(
        "ar",
        NumberFormat::new()
            .numbering_system(NumberingSystem::Arab)
            .native_separators(true)
            .fraction_digits(2, 2),
    )
    .expect("ar native nf");
    let formatted = nf_native.format_float(1234.56).expect("format float");
    assert!(
        formatted.contains('٫') && formatted.contains('٬'),
        "native Arabic-Indic separators expected (٫ and ٬), got: {formatted}"
    );

    let nf_pct = NumberFormatter::with_config(
        "ar",
        NumberFormat::new()
            .style(NumberStyle::Percent)
            .numbering_system(NumberingSystem::Arab)
            .native_separators(true),
    )
    .expect("ar native pct");
    let pct = nf_pct.format_float(0.75).expect("format pct");
    assert!(
        pct.contains('٪'),
        "native Arabic percent sign (٪) expected, got: {pct}"
    );

    // Default native_separators(false) keeps ASCII separators while still using Eastern Arabic digits.
    let nf_default = NumberFormatter::with_config(
        "ar",
        NumberFormat::new()
            .numbering_system(NumberingSystem::Arab)
            .fraction_digits(2, 2),
    )
    .expect("ar default nf");
    let default_formatted = nf_default.format_float(1234.56).expect("format default");
    assert!(
        default_formatted.contains('١') && !default_formatted.contains('٫'),
        "default numbering_system(Arab) without native_separators should keep ASCII separators: {default_formatted}"
    );

    eprintln!(
        "{{\"scenario\":\"arabic_native_separators\",\"seed\":0,\"mutations_verified\":3,\"pass\":true}}"
    );
}

#[test]
fn cldr45_spanish_and_french_many_plural_rule() {
    let es = PluralRule::for_locale("es");
    let fr = PluralRule::for_locale("fr");
    assert!(matches!(es, PluralRule::Spanish));
    assert!(matches!(fr, PluralRule::French));

    for (tag, rule) in [("es", &es), ("fr", &fr)] {
        assert_eq!(
            rule.categorize(1_000_000),
            PluralCategory::Many,
            "{tag} 1_000_000 must be Many per CLDR 45"
        );
        assert_eq!(
            rule.categorize(2_000_000),
            PluralCategory::Many,
            "{tag} 2_000_000 must be Many per CLDR 45"
        );
        assert_eq!(
            rule.categorize(1_000_001),
            PluralCategory::Other,
            "{tag} 1_000_001 must be Other"
        );
    }
    assert_eq!(es.categorize(0), PluralCategory::Other);
    assert_eq!(es.categorize(1), PluralCategory::One);
    assert_eq!(fr.categorize(0), PluralCategory::One);
    assert_eq!(fr.categorize(1), PluralCategory::One);

    // CLDR 45: Italian shares Spanish's `Many` rule for exact millions, while
    // Hindi and Bengali have `one` (n <= 1) and `other` only (no `many`).
    let it = PluralRule::for_locale("it");
    assert_eq!(it.categorize(1), PluralCategory::One);
    assert_eq!(it.categorize(1_000_000), PluralCategory::Many);
    assert_eq!(it.categorize(1_000_001), PluralCategory::Other);

    for tag in ["hi", "bn"] {
        let rule = PluralRule::for_locale(tag);
        assert_eq!(rule.categorize(0), PluralCategory::One);
        assert_eq!(rule.categorize(1), PluralCategory::One);
        assert_eq!(
            rule.categorize(1_000_000),
            PluralCategory::Other,
            "{tag} has no CLDR `many` category"
        );
    }

    eprintln!(
        "{{\"scenario\":\"cldr45_many_plurals\",\"seed\":0,\"mutations_verified\":14,\"pass\":true}}"
    );
}

#[test]
fn arab_native_separators_preserve_currency_symbol_and_non_english_order() {
    // Arabic currency symbol `ر.س` must keep its literal ASCII dot, never `ر٫س`.
    let ar_cur = NumberFormatter::with_config(
        "ar",
        NumberFormat::new()
            .style(NumberStyle::Currency {
                code: Some("SAR"),
                symbol: None,
            })
            .numbering_system(NumberingSystem::Arab)
            .native_separators(true)
            .fraction_digits(2, 2),
    )
    .expect("ar currency");
    let formatted_ar = ar_cur.format_float(1234.56).expect("format ar currency");
    assert!(
        formatted_ar.contains("ر.س") && !formatted_ar.contains("ر٫س"),
        "Arabic native_separators must not corrupt currency symbol `ر.س`: {formatted_ar}"
    );
    assert!(
        formatted_ar.contains("١٬٢٣٤٫٥٦"),
        "Arabic native_separators must format digits & numeric separators: {formatted_ar}"
    );

    // Non-English locale (`de` uses `.` grouping, `,` decimal): native_separators
    // must NOT swap decimal and thousands separators!
    let de_arab = NumberFormatter::with_config(
        "de",
        NumberFormat::new()
            .numbering_system(NumberingSystem::Arab)
            .native_separators(true)
            .fraction_digits(2, 2),
    )
    .expect("de arab");
    let formatted_de = de_arab.format_float(1234.56).expect("format de arab");
    assert_eq!(
        formatted_de, "١٬٢٣٤٫٥٦",
        "native_separators must never swap grouping and decimal in comma-decimal locales"
    );
}

#[test]
fn bcp47_lookup_stops_before_extension_and_private_use_singletons() {
    use ftui_i18n::lookup_locale_data;

    // `-u-ca-gregory` has extension key `ca` (calendar), NOT region `CA` (Canada)!
    assert_eq!(lookup_locale_data("fr-u-ca-gregory").unwrap().tag, "fr");
    assert_eq!(
        lookup_locale_data("fr-Latn-u-ca-iso8601").unwrap().tag,
        "fr"
    );
    assert_eq!(lookup_locale_data("en-x-gb").unwrap().tag, "en");
    assert_eq!(lookup_locale_data("es-x-mx").unwrap().tag, "es");
    // Real region BEFORE extension still resolves properly:
    assert_eq!(
        lookup_locale_data("fr-CA-u-ca-gregory").unwrap().tag,
        "fr-CA"
    );
    assert_eq!(
        lookup_locale_data("en-Latn-GB-u-hc-h23").unwrap().tag,
        "en-GB"
    );
}

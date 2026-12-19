/* Fixed-size buffers at native boundary; global locale/timezone are never mutated. Rust owns thread-local plural/date/number formats (ICU supplies CLDR); other allocations stay per-call; civil values format in UTC. */
#include <stdlib.h>
#include <unicode/ucal.h>
#include <unicode/udat.h>
#include <unicode/udatpg.h>
#include <unicode/unum.h>
#include <unicode/ulocdata.h>
#include <unicode/upluralrules.h>
#include <unicode/ustring.h>
#include <stdint.h>

static const UChar utc[] = {'U','T','C',0};

static int utf8(const UChar *text, int length, char *out, int capacity, UErrorCode error) {
    if (U_FAILURE(error)) return -1;
    int32_t written = 0;
    u_strToUTF8(out, capacity, &written, text, length, &error);
    return U_FAILURE(error) ? -1 : written;
}

/* A proleptic Gregorian calendar in UTC that refuses a day the month does not
 * have rather than rolling it over, holding no date yet. */
static UCalendar *strict_calendar(const char *locale, UErrorCode *error) {
    UCalendar *cal = ucal_open(utc, -1, locale, UCAL_GREGORIAN, error);
    if (U_FAILURE(*error)) {
        if (cal) ucal_close(cal);
        return NULL;
    }
    ucal_setGregorianChange(cal, -8.64e15, error);
    ucal_setAttribute(cal, UCAL_LENIENT, 0);
    return cal;
}

static void set_civil(UCalendar *cal, const int32_t *civil, UErrorCode *error) {
    ucal_clear(cal);
    ucal_setDateTime(cal, civil[0], civil[1]-1, civil[2], civil[3], civil[4], civil[5], error);
}

static UCalendar *calendar(const char *locale, const int32_t *civil, UErrorCode *error) {
    UCalendar *cal = strict_calendar(locale, error);
    if (!cal) return NULL;
    set_civil(cal, civil, error);
    return cal;
}

/* A date format for one locale and skeleton, and the calendar it formats
 * through. Opening one reads the locale's pattern data, which costs hundreds of
 * microseconds; formatting through one that is open costs a few. */
typedef struct {
    UDateFormat *format;
    UCalendar *calendar;
} SdDateFormat;

/* skeletons are internal constants, never patterns supplied by a client. The
 * pattern is chosen in pattern_locale and written in locale. */
SdDateFormat *sd_locale_date_open(const char *locale, const char *pattern_locale,
                                  const char *skeleton) {
    UErrorCode error = U_ZERO_ERROR;
    UChar skel[64], pattern[128];
    int32_t skel_len = 0;
    u_strFromUTF8(skel, 64, &skel_len, skeleton, -1, &error);
    UDateTimePatternGenerator *generator = U_FAILURE(error) ? NULL : udatpg_open(pattern_locale, &error);
    int32_t length = U_FAILURE(error) ? 0 : udatpg_getBestPattern(generator, skel, skel_len, pattern, 128, &error);
    if (generator) udatpg_close(generator);
    UDateFormat *format = U_FAILURE(error) ? NULL : udat_open(UDAT_PATTERN, UDAT_PATTERN, locale, utc, -1,
                                  pattern, length, &error);
    UCalendar *cal = U_FAILURE(error) ? NULL : strict_calendar(locale, &error);
    if (U_SUCCESS(error)) udat_setCalendar(format, cal);
    SdDateFormat *opened = U_FAILURE(error) ? NULL : malloc(sizeof *opened);
    if (!opened) {
        if (format) udat_close(format);
        if (cal) ucal_close(cal);
        return NULL;
    }
    opened->format = format;
    opened->calendar = cal;
    return opened;
}

void sd_locale_date_close(SdDateFormat *opened) {
    udat_close(opened->format);
    ucal_close(opened->calendar);
    free(opened);
}

int sd_locale_date_format(SdDateFormat *opened, const int32_t *civil, char *out, int capacity) {
    UErrorCode error = U_ZERO_ERROR;
    UChar text[512];
    set_civil(opened->calendar, civil, &error);
    int32_t length = U_FAILURE(error) ? 0 : udat_formatCalendar(opened->format, opened->calendar, text, 512, NULL, &error);
    return utf8(text, length, out, capacity, error);
}

UNumberFormat *sd_locale_number_open(const char *locale, int currency) {
    UErrorCode error = U_ZERO_ERROR;
    UNumberFormat *format = unum_open(currency ? UNUM_CURRENCY : UNUM_DECIMAL,
                                    NULL, 0, locale, NULL, &error);
    if (U_FAILURE(error)) {
        if (format) unum_close(format);
        return NULL;
    }
    return format;
}

void sd_locale_number_close(UNumberFormat *format) { unum_close(format); }

int sd_locale_number(const UNumberFormat *format, double number, char *out, int capacity) {
    UErrorCode error = U_ZERO_ERROR;
    UChar text[256];
    int32_t length = unum_formatDouble(format, number, text, 256, NULL, &error);
    return utf8(text, length, out, capacity, error);
}

/* Decimal strings retain all digits of a Rust integer, including u128. Every
 * attribute this sets is set on every call, so one decimal format serves every
 * precision and grouping. */
int sd_locale_decimal(UNumberFormat *format, const char *number, int places,
                      int grouping, char *out, int capacity) {
    UErrorCode error = U_ZERO_ERROR;
    unum_setAttribute(format, UNUM_GROUPING_USED, grouping);
    unum_setAttribute(format, UNUM_MIN_FRACTION_DIGITS, places);
    unum_setAttribute(format, UNUM_MAX_FRACTION_DIGITS, places);
    UChar text[1024];
    int32_t length = unum_formatDecimal(format, number, -1, text, 1024, NULL, &error);
    return utf8(text, length, out, capacity, error);
}

int sd_locale_conventions(const char *locale, int32_t *out) {
    UErrorCode error = U_ZERO_ERROR;
    int32_t civil[] = {2024,1,1,0,0,0};
    UCalendar *cal = calendar(locale, civil, &error);
    if (!cal) return -1;
    out[0] = (ucal_getAttribute(cal, UCAL_FIRST_DAY_OF_WEEK)+5)%7;
    out[1] = ucal_getAttribute(cal, UCAL_MINIMAL_DAYS_IN_FIRST_WEEK);
    out[2] = ulocdata_getMeasurementSystem(locale, &error);
    ucal_close(cal);
    return U_FAILURE(error) ? -1 : 0;
}

int sd_locale_twelve_hour(const char *locale) {
    UErrorCode error = U_ZERO_ERROR;
    UDateTimePatternGenerator *generator = udatpg_open(locale, &error);
    if (U_FAILURE(error)) {
        if (generator) udatpg_close(generator);
        return -1;
    }
    UDateFormatHourCycle cycle = udatpg_getDefaultHourCycle(generator, &error);
    udatpg_close(generator);
    if (U_FAILURE(error)) return -1;
    return cycle == UDAT_HOUR_CYCLE_11 || cycle == UDAT_HOUR_CYCLE_12;
}

int sd_locale_week(const char *locale, const int32_t *civil, int32_t *out) {
    UErrorCode error = U_ZERO_ERROR;
    UCalendar *cal = calendar(locale, civil, &error);
    if (!cal) return -1;
    out[0] = ucal_get(cal, UCAL_YEAR_WOY, &error);
    out[1] = ucal_get(cal, UCAL_WEEK_OF_YEAR, &error);
    ucal_close(cal);
    return U_FAILURE(error) ? -1 : 0;
}

int sd_locale_valid(const int32_t *civil) {
    UErrorCode error = U_ZERO_ERROR;
    UCalendar *cal = calendar("en_US", civil, &error);
    if (!cal) return -1;
    (void) ucal_getMillis(cal, &error);
    ucal_close(cal);
    return U_FAILURE(error) ? -1 : 0;
}

UPluralRules *sd_locale_plural_open(const char *locale) {
    UErrorCode error = U_ZERO_ERROR;
    UPluralRules *rules = uplrules_open(locale, &error);
    return U_FAILURE(error) ? NULL : rules;
}

void sd_locale_plural_close(UPluralRules *rules) { uplrules_close(rules); }

int sd_locale_plural(const UPluralRules *rules, double number, char *out, int capacity) {
    UErrorCode error = U_ZERO_ERROR;
    UChar text[32];
    int length = uplrules_select(rules, number, text, 32, &error);
    return utf8(text, length, out, capacity, error);
}

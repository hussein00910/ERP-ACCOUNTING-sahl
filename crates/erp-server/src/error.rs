use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

/// API error. Clients receive `{"code": "...", "message_ar": "..."}`:
/// a stable English `code` and an Arabic user-facing message.
#[derive(Debug)]
pub enum ApiError {
    Unauthorized,
    Forbidden,
    NotFound,
    /// State conflict; the payload is the stable English `code`.
    Conflict(&'static str),
    /// Business-rule violation; the payload is the stable English `code`.
    Unprocessable(&'static str),
    Internal,
}

impl ApiError {
    fn parts(&self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "غير مصرح. يرجى تسجيل الدخول",
            ),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "ليست لديك صلاحية لتنفيذ هذا الإجراء",
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "العنصر المطلوب غير موجود",
            ),
            Self::Conflict(code) => (StatusCode::CONFLICT, code, conflict_message(code)),
            Self::Unprocessable(code) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                unprocessable_message(code),
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "حدث خطأ داخلي في الخادم",
            ),
        }
    }
}

/// Arabic message for each 422 `code`. Add a row here whenever a new
/// `ApiError::Unprocessable` code is introduced; unknown codes get a neutral
/// fallback.
fn unprocessable_message(code: &str) -> &'static str {
    match code {
        "invalid_body" => "البيانات المرسلة غير صالحة أو ناقصة",
        "invalid_kind" => "نوع الحساب غير صالح",
        "empty_code" => "رمز الحساب مطلوب",
        "empty_name" => "اسم الحساب بالعربية مطلوب",
        // Limits mirror CODE_MAX_CHARS / NAME_MAX_CHARS in accounts.rs.
        "invalid_code" => "رمز الحساب غير صالح: يجب ألا يتجاوز 32 حرفًا وألا يحتوي على أحرف تحكم",
        "invalid_name" => "اسم الحساب غير صالح: يجب ألا يتجاوز 200 حرف وألا يحتوي على أحرف تحكم",
        "kind_mismatch" => "يجب أن يكون نوع الحساب مطابقًا لنوع الحساب الأب",
        "unknown_parent" => "الحساب الأب غير موجود",
        "parent_not_group" => "الحساب الأب ليس حساب مجموعة، ولا يمكن إضافة حسابات تحته",
        // Journal entries (journal.rs). Limits mirror MEMO_MAX_CHARS / MAX_LINES there.
        "invalid_date" => "التاريخ غير صالح: يجب أن يكون تاريخًا صحيحًا بالصيغة YYYY-MM-DD",
        "invalid_amount" => {
            "المبلغ غير صالح: يجب أن يكون رقمًا موجبًا بخانتين عشريتين على الأكثر، مثل 1150.00"
        }
        "invalid_line" => "كل سطر في القيد يجب أن يحمل مبلغًا موجبًا في جانب واحد فقط: مدين أو دائن",
        "unknown_branch" => "الفرع غير موجود، أو غير نشط ولا يمكن الترحيل إليه",
        "invalid_source" => {
            "نوع مصدر القيد غير مقبول: يجب أن يكون من الأنواع المعتمدة للترحيل، وليس فارغًا ولا قيدًا عكسيًا"
        }
        "invalid_memo" => "البيان غير صالح: يجب ألا يتجاوز 500 حرف وألا يحتوي على أحرف تحكم",
        "too_many_lines" => "عدد أسطر القيد كبير جدًا: الحد الأقصى 500 سطر",
        "too_few_lines" => "القيد يجب أن يحتوي على سطرين على الأقل",
        "unknown_account" => "حساب مذكور في الطلب غير موجود في دليل الحسابات",
        "not_postable" => {
            "حساب المجموعة لا يقبل قيودًا ولا يصدر له كشف حساب؛ اختر حسابًا فرعيًا قابلًا للترحيل"
        }
        "unbalanced" => "القيد غير متوازن: يجب أن يتساوى مجموع المدين مع مجموع الدائن",
        "amount_overflow" => "مجموع المبالغ يتجاوز الحد المسموح به",
        // Reports (reports/). `unknown_account`, `not_postable`,
        // `unknown_branch`, `invalid_date`, `invalid_code` and
        // `amount_overflow` above are shared with it.
        "invalid_range" => "النطاق غير صالح: يجب ألا تكون بداية النطاق بعد نهايته",
        "invalid_reversal_date" => "تاريخ القيد العكسي لا يمكن أن يسبق تاريخ القيد الأصلي",
        "date_out_of_range" => {
            "التاريخ خارج النطاق المسموح للترحيل: يجب أن يقع بين 2000-01-01 و2100-12-31"
        }
        "too_many_rows" => {
            "عدد أسطر التقرير في هذه الفترة يتجاوز 20000 سطر: ضيّق نطاق التواريخ أو الحسابات"
        }
        // Report export (reports/export.rs).
        "invalid_format" => "صيغة التصدير غير مدعومة (json أو pdf أو xlsx)",
        "invalid_lang" => "اللغة غير مدعومة (ar أو en)",
        // Vouchers (vouchers.rs).
        "zero_amount" => "المبلغ لا يمكن أن يكون صفرًا: يجب أن يكون أكبر من صفر",
        "same_account" => "حساب الصندوق أو البنك والحساب المقابل يجب أن يكونا حسابين مختلفين",
        // Backups (backup/).
        "backup_not_configured" => "النسخ الاحتياطي غير مُعدّ على السيرفر",
        // Users and the audit log (users.rs). Limits mirror USERNAME_*_CHARS there.
        "invalid_username" => "اسم المستخدم غير صالح: من 3 إلى 64 حرفًا، بلا مسافات ولا أحرف تحكم",
        "weak_password" => "كلمة المرور ضعيفة: يجب ألا تقل عن 12 حرفًا",
        "unknown_role" => "الدور غير موجود",
        "last_admin" => {
            "لا يمكن تنفيذ هذا التغيير: يجب أن يبقى مستخدم نشط واحد على الأقل يملك صلاحية إدارة المستخدمين"
        }
        "invalid_tz_offset" => "فرق التوقيت غير صالح",
        "invalid_action" => "اسم العملية غير صالح",
        // Master data and posting settings (masters.rs).
        "invalid_party_kind" => "النوع غير صالح: عميل أو مورد",
        "invalid_item_kind" => "نوع الصنف غير صالح: مخزني أو خدمة",
        "invalid_vat_number" => "الرقم الضريبي غير صالح: 15 رقمًا يبدأ وينتهي بالرقم 3",
        "invalid_quantity" => "الكمية غير صالحة: رقم موجب بثلاث خانات عشرية على الأكثر",
        "invalid_vat_rate" => "نسبة الضريبة غير صالحة: من 0 إلى 100 بخانتين عشريتين على الأكثر",
        "invalid_unit" => "اسم الوحدة غير صالح",
        "invalid_barcode" => "الباركود غير صالح",
        "invalid_phone" => "رقم الهاتف غير صالح",
        "invalid_address" => "العنوان غير صالح",
        "unknown_setting" => "إعداد الترحيل غير معروف",
        "setting_kind_mismatch" => "نوع الحساب لا يناسب هذا الإعداد",
        "setting_needs_group" => "هذا الإعداد يحتاج حسابًا رئيسيًا (مجموعة) لا حسابًا فرعيًا",
        "setting_missing" => {
            "إعدادات الترحيل غير مكتملة: حدّد الحسابات المطلوبة في شاشة إعدادات الترحيل"
        }
        "group_not_configured" => "لم يُحدَّد الحساب الرئيسي للعملاء أو الموردين في إعدادات الترحيل",
        "group_full" => "امتلأ الحساب الرئيسي: لا يتسع لحسابات فرعية جديدة (9999 حسابًا)",
        // Company profile (company.rs).
        "empty_company_name" => "اسم المنشأة بالعربية مطلوب",
        "invalid_company_name" => "اسم المنشأة غير صالح: 200 حرف على الأكثر ولا يتجاوز 255 بايت",
        "invalid_company_field" => "قيمة غير صالحة في بيانات المنشأة: 100 حرف على الأكثر",
        // Invoices and stock (invoices.rs).
        "invalid_payment" => "طريقة الدفع غير صالحة (نقدي أو آجل)",
        "invalid_ref" => "رقم فاتورة المورد غير صالح: 64 حرفًا على الأكثر",
        "unknown_invoice" => "الفاتورة الأصلية غير موجودة",
        "invalid_original" => "الفاتورة الأصلية لا تناسب هذا المرتجع",
        "unknown_party" => "العميل أو المورد غير موجود أو موقوف",
        "unknown_warehouse" => "المستودع غير موجود أو موقوف",
        "party_required" => "الفاتورة الآجلة تحتاج عميلًا أو موردًا",
        "unknown_item" => "الصنف غير موجود أو موقوف",
        "invalid_discount" => "الخصم أكبر من قيمة السطر",
        "return_exceeds" => "الكمية المرتجعة أكبر من المتبقي في الفاتورة الأصلية",
        "insufficient_stock" => "الكمية غير متوفرة في المستودع",
        "invalid_building_no" => "رقم المبنى غير صالح: 4 أرقام",
        "invalid_postal_code" => "الرمز البريدي غير صالح: 5 أرقام",
        // ZATCA phase 2 (zatca.rs, erp-zatca).
        "zatca_invalid_environment" => {
            "بيئة الهيئة غير صالحة: developer-portal أو simulation أو core"
        }
        "zatca_invalid_otp" => "رمز التحقق (OTP) غير صالح: 6 أرقام من بوابة فاتورة",
        "zatca_invalid_csr_vat_number" => "الرقم الضريبي للمنشأة غير صالح لطلب الشهادة",
        "zatca_invalid_csr_invoice_types" => "أنواع الفواتير غير صالحة لطلب الشهادة",
        "zatca_invalid_csr_field" => {
            "بيانات طلب الشهادة ناقصة: اسم المنشأة والفرع والنشاط والعنوان مطلوبة"
        }
        "zatca_incomplete_seller_vat" => "أكمل اسم المنشأة ورقمها الضريبي في بيانات المنشأة",
        "zatca_incomplete_seller_cr_number" => "أكمل رقم السجل التجاري في بيانات المنشأة",
        "zatca_incomplete_seller_address" => {
            "أكمل العنوان الوطني للمنشأة: الشارع، رقم المبنى (4 أرقام)، الحي، المدينة، الرمز البريدي (5 أرقام)"
        }
        "zatca_incomplete_buyer_vat" => "الفاتورة الضريبية القياسية تحتاج اسم العميل ورقمه الضريبي",
        "zatca_incomplete_buyer_address" => {
            "الفاتورة الضريبية القياسية تحتاج العنوان الوطني للعميل: الشارع، رقم المبنى، الحي، المدينة، الرمز البريدي"
        }
        "zatca_incomplete_note_reference" => {
            "الإشعار الدائن أو المدين يحتاج الفاتورة الأصلية وسبب الإصدار"
        }
        "zatca_incomplete_invoice" => "بيانات الفاتورة ناقصة أو غير صالحة للإرسال إلى الهيئة",
        "zatca_unsupported_zero_rated_line" => {
            "الأصناف المعفاة أو الخاضعة لنسبة صفر غير مدعومة بعد في الربط مع الهيئة"
        }
        "zatca_qr_value_too_long" => "قيمة في رمز QR تتجاوز 255 بايت (غالبًا اسم المنشأة)",
        "zatca_invalid_key" => "المفتاح الخاص المحفوظ للجهاز غير صالح: أعد تسجيل الجهاز",
        "zatca_invalid_certificate" => "الشهادة المستلمة من الهيئة غير صالحة",
        "zatca_not_a_sale" => "الربط مع الهيئة لفواتير المبيعات ومرتجعاتها فقط",
        // Quotations (quotations.rs) and stock documents (stock_docs.rs).
        "invalid_valid_until" => "تاريخ انتهاء العرض غير صالح: يجب ألا يسبق تاريخ العرض",
        "invalid_status" => "حالة العرض غير صالحة: مفتوح أو محوَّل أو ملغى",
        "duplicate_line" => "الصنف مكرر في المستند: اجمع كميته في سطر واحد",
        "cost_required" => {
            "لا يوجد رصيد لهذا الصنف في المستودع لحساب تكلفته: أدخل تكلفة الوحدة للكمية الزائدة"
        }
        "same_warehouse" => "مستودع التحويل منه وإليه متماثلان: اختر مستودعين مختلفين",
        _ => UNPROCESSABLE_FALLBACK,
    }
}

const UNPROCESSABLE_FALLBACK: &str = "تعذّر تنفيذ الطلب لأن البيانات المرسلة غير صالحة";

/// Arabic message for each 409 `code`; unknown codes get a neutral fallback.
fn conflict_message(code: &str) -> &'static str {
    match code {
        "duplicate_code" => "رمز الحساب مستخدم من قبل",
        "already_reversed" => "تم عكس هذا القيد من قبل، ولا يمكن عكسه مرة أخرى",
        "cannot_reverse_reversal" => "هذا القيد هو قيد عكسي بنفسه، ولا يمكن عكسه",
        "backup_running" => "توجد عملية نسخ احتياطي قيد التنفيذ بالفعل",
        "duplicate_username" => "اسم المستخدم مستخدم من قبل",
        "duplicate_item" => "رمز الصنف أو الباركود مستخدم من قبل",
        "duplicate_warehouse" => "رمز المستودع مستخدم من قبل",
        "document_entry" => {
            "هذا القيد صادر عن مستند (فاتورة أو تسوية مخزون) ولا يُعكس يدويًا: استخدم المرتجع أو تسوية جديدة"
        }
        "quotation_closed" => "عرض السعر محوَّل أو ملغى ولا يمكن تغييره",
        "quotation_expired" => "انتهت صلاحية عرض السعر قبل تاريخ الفاتورة: أنشئ عرضًا جديدًا",
        "zatca_not_onboarded" => {
            "لم يُسجَّل الجهاز لدى الهيئة بعد: أكمل التسجيل من شاشة الربط مع الهيئة"
        }
        "zatca_unreachable" => "تعذّر الاتصال بمنصة الهيئة (فاتورة): تحقق من الإنترنت ثم أعد المحاولة",
        "zatca_rejected" => "رفضت منصة الهيئة الطلب: راجع رسائل الهيئة المرفقة",
        _ => CONFLICT_FALLBACK,
    }
}

const CONFLICT_FALLBACK: &str = "تعارض مع حالة البيانات الحالية";

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        tracing::error!(error = %err, "database error");
        Self::Internal
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message_ar) = self.parts();
        (
            status,
            Json(json!({ "code": code, "message_ar": message_ar })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn render(err: ApiError) -> (StatusCode, serde_json::Value) {
        let response = err.into_response();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[test]
    fn every_unprocessable_code_has_a_specific_message() {
        // All 422 codes the server produces so far.
        let codes = [
            "invalid_body",
            "invalid_kind",
            "empty_code",
            "empty_name",
            "invalid_code",
            "invalid_name",
            "kind_mismatch",
            "unknown_parent",
            "parent_not_group",
            "invalid_date",
            "invalid_amount",
            "invalid_line",
            "unknown_branch",
            "invalid_memo",
            "too_many_lines",
            "too_few_lines",
            "unknown_account",
            "not_postable",
            "unbalanced",
            "amount_overflow",
            "zero_amount",
            "same_account",
            "invalid_range",
            "too_many_rows",
            "invalid_source",
            "invalid_reversal_date",
            "date_out_of_range",
            "invalid_format",
            "invalid_lang",
            "backup_not_configured",
            "invalid_username",
            "weak_password",
            "unknown_role",
            "last_admin",
            "invalid_tz_offset",
            "invalid_action",
            "invalid_party_kind",
            "invalid_item_kind",
            "invalid_vat_number",
            "invalid_quantity",
            "invalid_vat_rate",
            "invalid_unit",
            "invalid_barcode",
            "invalid_phone",
            "invalid_address",
            "unknown_setting",
            "setting_kind_mismatch",
            "setting_needs_group",
            "setting_missing",
            "group_not_configured",
            "group_full",
            "empty_company_name",
            "invalid_company_name",
            "invalid_company_field",
            "invalid_payment",
            "invalid_ref",
            "unknown_invoice",
            "invalid_original",
            "unknown_party",
            "unknown_warehouse",
            "party_required",
            "unknown_item",
            "invalid_discount",
            "return_exceeds",
            "insufficient_stock",
            "invalid_building_no",
            "invalid_postal_code",
            "zatca_invalid_environment",
            "zatca_invalid_otp",
            "zatca_invalid_csr_vat_number",
            "zatca_invalid_csr_invoice_types",
            "zatca_invalid_csr_field",
            "zatca_incomplete_seller_vat",
            "zatca_incomplete_seller_cr_number",
            "zatca_incomplete_seller_address",
            "zatca_incomplete_buyer_vat",
            "zatca_incomplete_buyer_address",
            "zatca_incomplete_note_reference",
            "zatca_incomplete_invoice",
            "zatca_unsupported_zero_rated_line",
            "zatca_qr_value_too_long",
            "zatca_invalid_key",
            "zatca_invalid_certificate",
            "zatca_not_a_sale",
            "invalid_valid_until",
            "invalid_status",
            "duplicate_line",
            "cost_required",
            "same_warehouse",
        ];
        let mut seen = std::collections::HashSet::new();
        for code in codes {
            let message = unprocessable_message(code);
            assert_ne!(message, UNPROCESSABLE_FALLBACK, "{code} has no message");
            assert!(seen.insert(message), "{code} shares its message");
        }
        assert_eq!(
            unprocessable_message("some_future_code"),
            UNPROCESSABLE_FALLBACK
        );
    }

    #[test]
    fn every_conflict_code_has_a_specific_message() {
        let codes = [
            "duplicate_code",
            "already_reversed",
            "cannot_reverse_reversal",
            "backup_running",
            "duplicate_username",
            "duplicate_item",
            "duplicate_warehouse",
            "document_entry",
            "zatca_not_onboarded",
            "zatca_unreachable",
            "zatca_rejected",
            "quotation_closed",
            "quotation_expired",
        ];
        let mut seen = std::collections::HashSet::new();
        for code in codes {
            let message = conflict_message(code);
            assert_ne!(message, CONFLICT_FALLBACK, "{code} has no message");
            assert!(seen.insert(message), "{code} shares its message");
        }
        assert_eq!(conflict_message("some_future_code"), CONFLICT_FALLBACK);
    }

    #[tokio::test]
    async fn variants_map_to_status_and_code() {
        let cases = [
            (
                ApiError::Unauthorized,
                StatusCode::UNAUTHORIZED,
                "unauthorized",
            ),
            (ApiError::Forbidden, StatusCode::FORBIDDEN, "forbidden"),
            (ApiError::NotFound, StatusCode::NOT_FOUND, "not_found"),
            (
                ApiError::Conflict("duplicate_code"),
                StatusCode::CONFLICT,
                "duplicate_code",
            ),
            (
                ApiError::Unprocessable("unbalanced_entry"),
                StatusCode::UNPROCESSABLE_ENTITY,
                "unbalanced_entry",
            ),
            (
                ApiError::Internal,
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
            ),
        ];
        for (err, expected_status, expected_code) in cases {
            let (status, body) = render(err).await;
            assert_eq!(status, expected_status);
            assert_eq!(body["code"], expected_code);
            assert!(!body["message_ar"].as_str().unwrap().is_empty());
        }
    }
}

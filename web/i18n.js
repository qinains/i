import {copy} from './ui-copy.js';
import {languages,catalogs} from './locale-catalog.js';
const translations = {
    'en': {
        'ui.download': '📦 Download',
        'ui.clear': '🗑️ Clear',
        'ui.new_session': 'New Session',
        'ui.cancel': 'Cancel',
        'ui.profile': 'Profile:',
        'ui.load': 'Load',
        'ui.save_as': 'Save as',
        'ui.delete': 'Delete',
        'ui.save': 'Save',
        'ui.clear_all': 'Clear all',
        'ui.base_url': 'Base URL',
        'ui.model': 'Model',
        'ui.api_key': 'API key',
        'ui.connection': 'Connection',
        'ui.direct': 'Direct (requires API CORS support)',
        'ui.relay': 'Own same-origin relay',
        'ui.stream': 'Stream model output',
        'ui.relay_token': 'Relay access token (relay only)',
        'ui.custom_headers': 'Custom headers',
        'ui.max_steps': 'Max steps',
        'ui.max_tokens': 'Max output tokens',
        'ui.use_max_tokens': 'Use max_tokens (uncheck for max_completion_tokens)',
        'ui.remember_config': 'Remember this browser\'s configuration (including API key)',
        'ui.task': 'Task: ',
        'ui.allow': 'Allow',
        'ui.deny': 'Deny',
        'ui.ready': 'Ready',
        'ui.processing': 'Processing...',
        'ui.unavailable': 'Unavailable',
        'ui.workspace': 'Workspace: /workspace',
        'ui.settings': 'Settings',
        'ui.api_config': 'API Configuration',
        'ui.advanced': 'Advanced',
        'ui.folders': 'Folders',
        'ui.test_connection': '🔍 Test Connection',
    },
    'zh-CN': {
        'ui.download': '📦 下载',
        'ui.clear': '🗑️ 清空',
        'ui.new_session': '新会话',
        'ui.cancel': '取消',
        'ui.profile': '配置：',
        'ui.load': '加载',
        'ui.save_as': '另存为',
        'ui.delete': '删除',
        'ui.save': '保存',
        'ui.clear_all': '清除全部',
        'ui.base_url': '接口地址',
        'ui.model': '模型',
        'ui.api_key': 'API 密钥',
        'ui.connection': '连接方式',
        'ui.direct': '直连（需要 API 支持 CORS）',
        'ui.relay': '自建同源中继',
        'ui.stream': '流式输出',
        'ui.relay_token': '中继访问令牌（仅中继模式）',
        'ui.custom_headers': '自定义请求头',
        'ui.max_steps': '最大步数',
        'ui.max_tokens': '最大输出令牌',
        'ui.use_max_tokens': '使用 max_tokens（取消选中则使用 max_completion_tokens）',
        'ui.remember_config': '记住此浏览器的配置（包括 API 密钥）',
        'ui.task': '任务：',
        'ui.allow': '允许',
        'ui.deny': '拒绝',
        'ui.ready': '就绪',
        'ui.processing': '处理中...',
        'ui.unavailable': '不可用',
        'ui.workspace': '工作区：/workspace',
        'ui.settings': '设置',
        'ui.api_config': 'API 配置',
        'ui.advanced': '高级选项',
        'ui.folders': '文件夹',
        'ui.test_connection': '🔍 测试连接',
    },
    'zh-TW': {
        'ui.download': '📦 下載',
        'ui.clear': '🗑️ 清空',
        'ui.new_session': '新會話',
        'ui.cancel': '取消',
        'ui.profile': '配置：',
        'ui.load': '載入',
        'ui.save_as': '另存為',
        'ui.delete': '刪除',
        'ui.save': '儲存',
        'ui.clear_all': '清除全部',
        'ui.base_url': '介面位址',
        'ui.model': '模型',
        'ui.api_key': 'API 金鑰',
        'ui.connection': '連線方式',
        'ui.direct': '直連（需要 API 支援 CORS）',
        'ui.relay': '自建同源中繼',
        'ui.stream': '流式輸出',
        'ui.relay_token': '中繼存取權杖（僅中繼模式）',
        'ui.custom_headers': '自訂請求標頭',
        'ui.max_steps': '最大步數',
        'ui.max_tokens': '最大輸出權杖',
        'ui.use_max_tokens': '使用 max_tokens（取消選取則使用 max_completion_tokens）',
        'ui.remember_config': '記下此瀏覽器的配置（包括 API 金鑰）',
        'ui.task': '任務：',
        'ui.allow': '允許',
        'ui.deny': '拒絕',
        'ui.ready': '就緒',
        'ui.processing': '處理中...',
        'ui.unavailable': '無法使用',
        'ui.workspace': '工作區：/workspace',
    },
    'ja': {
        'ui.download': '📦 ダウンロード',
        'ui.clear': '🗑️ クリア',
        'ui.new_session': '新しいセッション',
        'ui.cancel': 'キャンセル',
        'ui.profile': 'プロファイル：',
        'ui.load': '読み込み',
        'ui.save_as': '名前を付けて保存',
        'ui.delete': '削除',
        'ui.save': '保存',
        'ui.clear_all': 'すべてクリア',
        'ui.base_url': 'ベース URL',
        'ui.model': 'モデル',
        'ui.api_key': 'API キー',
        'ui.connection': '接続',
        'ui.direct': '直接（API CORS サポート必要）',
        'ui.relay': '独自の同一オリジンリレー',
        'ui.stream': 'ストリームモデル出力',
        'ui.relay_token': 'リレーアクセストークン（リレーのみ）',
        'ui.custom_headers': 'カスタムヘッダー',
        'ui.max_steps': '最大ステップ',
        'ui.max_tokens': '最大出力トークン',
        'ui.use_max_tokens': 'max_tokens を使用（チェックを外すと max_completion_tokens）',
        'ui.remember_config': 'このブラウザーの設定を記憶（API キー含む）',
        'ui.task': 'タスク：',
        'ui.allow': '許可',
        'ui.deny': '拒否',
        'ui.ready': '準備完了',
        'ui.processing': '処理中...',
        'ui.unavailable': '利用不可',
        'ui.workspace': 'ワークスペース：/workspace',
    },
    'ko': {
        'ui.download': '📦 다운로드',
        'ui.clear': '🗑️ 지우기',
        'ui.new_session': '새 세션',
        'ui.cancel': '취소',
        'ui.profile': '프로필:',
        'ui.load': '불러오기',
        'ui.save_as': '다른 이름으로 저장',
        'ui.delete': '삭제',
        'ui.save': '저장',
        'ui.clear_all': '모두 지우기',
        'ui.base_url': '베이스 URL',
        'ui.model': '모델',
        'ui.api_key': 'API 키',
        'ui.connection': '연결',
        'ui.direct': '직접 (API CORS 지원 필요)',
        'ui.relay': '자체 동일 오리진 릴레이',
        'ui.stream': '스트림 모델 출력',
        'ui.relay_token': '릴레이 액세스 토큰 (릴레이만)',
        'ui.custom_headers': '사용자 정의 헤더',
        'ui.max_steps': '최대 단계',
        'ui.max_tokens': '최대 출력 토큰',
        'ui.use_max_tokens': 'max_tokens 사용 (체크 해제 시 max_completion_tokens)',
        'ui.remember_config': '이 브라우저의 설정 기억 (API 키 포함)',
        'ui.task': '작업: ',
        'ui.allow': '허용',
        'ui.deny': '거부',
        'ui.ready': '준비',
        'ui.processing': '처리 중...',
        'ui.unavailable': '사용 불가',
        'ui.workspace': '작업 공간: /workspace',
    },
    'fr': {
        'ui.download': '📦 Télécharger',
        'ui.clear': '🗑️ Effacer',
        'ui.new_session': 'Nouvelle session',
        'ui.cancel': 'Annuler',
        'ui.profile': 'Profil :',
        'ui.load': 'Charger',
        'ui.save_as': 'Enregistrer sous',
        'ui.delete': 'Supprimer',
        'ui.save': 'Enregistrer',
        'ui.clear_all': 'Tout effacer',
        'ui.base_url': 'URL de base',
        'ui.model': 'Modèle',
        'ui.api_key': 'Clé API',
        'ui.connection': 'Connexion',
        'ui.direct': 'Direct (nécessite le support CORS de l\'API)',
        'ui.relay': 'Relais même origine propre',
        'ui.stream': 'Sortie du modèle en flux',
        'ui.relay_token': 'Jeton d\'accès relais (relais uniquement)',
        'ui.custom_headers': 'En-têtes personnalisés',
        'ui.max_steps': 'Étapes max',
        'ui.max_tokens': 'Jetons de sortie max',
        'ui.use_max_tokens': 'Utiliser max_tokens (décocher pour max_completion_tokens)',
        'ui.remember_config': 'Mémoriser la configuration de ce navigateur (clé API incluse)',
        'ui.task': 'Tâche : ',
        'ui.allow': 'Autoriser',
        'ui.deny': 'Refuser',
        'ui.ready': 'Prêt',
        'ui.processing': 'Traitement...',
        'ui.unavailable': 'Indisponible',
        'ui.workspace': 'Espace de travail : /workspace',
    },
    'de': {
        'ui.download': '📦 Herunterladen',
        'ui.clear': '🗑️ Löschen',
        'ui.new_session': 'Neue Sitzung',
        'ui.cancel': 'Abbrechen',
        'ui.profile': 'Profil:',
        'ui.load': 'Laden',
        'ui.save_as': 'Speichern unter',
        'ui.delete': 'Löschen',
        'ui.save': 'Speichern',
        'ui.clear_all': 'Alles löschen',
        'ui.base_url': 'Basis-URL',
        'ui.model': 'Modell',
        'ui.api_key': 'API-Schlüssel',
        'ui.connection': 'Verbindung',
        'ui.direct': 'Direkt (erfordert API CORS-Unterstützung)',
        'ui.relay': 'Eigenes gleichursprüngliches Relay',
        'ui.stream': 'Modellausgabe streamen',
        'ui.relay_token': 'Relay-Zugriffstoken (nur Relay)',
        'ui.custom_headers': 'Benutzerdefinierte Header',
        'ui.max_steps': 'Max Schritte',
        'ui.max_tokens': 'Max Ausgabetokens',
        'ui.use_max_tokens': 'max_tokens verwenden (deaktivieren für max_completion_tokens)',
        'ui.remember_config': 'Konfiguration dieses Browsers merken (einschließlich API-Schlüssel)',
        'ui.task': 'Aufgabe: ',
        'ui.allow': 'Erlauben',
        'ui.deny': 'Ablehnen',
        'ui.ready': 'Bereit',
        'ui.processing': 'Verarbeitung...',
        'ui.unavailable': 'Nicht verfügbar',
        'ui.workspace': 'Arbeitsbereich: /workspace',
    },
};

// Fallback to English for missing translations
function t(key, lang, values={}) {
    const alias=Object.keys(translations.en).find(name=>translations.en[name]===key);
    const text=copy[lang]?.[key] ?? translations[lang]?.[key] ?? (alias?translations[lang]?.[alias]:undefined) ?? catalogs[lang]?.[key] ?? (alias?catalogs[lang]?.[alias]:undefined) ?? translations.en[key] ?? key;
    return text.replace(/\{(\w+)\}/gu,(match,name)=>Object.hasOwn(values,name)?String(values[name]):match);
}
export function uiText(key,values={}){return t(key,document.documentElement.lang,values);}

export function populateLanguageSelect(select){
    const selected=select.value;
    select.replaceChildren(...languages.map(({code,name,dir})=>{
        const option=select.ownerDocument.createElement('option');option.value=code;option.textContent=name;option.lang=code;option.dir=dir;return option;
    }));
    if(languages.some(item=>item.code===selected))select.value=selected;
}

export function detectLanguage(preferences,supported=languages.map(item=>item.code)){
    for(const preference of preferences??[]){
        if(typeof preference!=='string')continue;
        const tag=preference.toLowerCase(),parts=tag.split('-');
        const exact=supported.find(language=>language.toLowerCase()===tag);if(exact)return exact;
        const family=parts[0];
        const candidate=family==='zh'
            ? parts.includes('hans')?'zh-CN':parts.includes('hant')||parts.some(part=>['tw','hk','mo'].includes(part))?'zh-TW':'zh-CN'
            : supported.find(language=>language.toLowerCase()===family);
        if(supported.includes(candidate))return candidate;
    }
    return supported.includes('en')?'en':supported[0]??'en';
}

export function applyTranslations(lang) {
    // Update all elements with data-i18n attribute
    document.querySelectorAll('[data-i18n]').forEach(el => {
        // Skip elements that have element children (e.g., buttons with SVG icons)
        if(el.querySelector('*'))return;
        const key = el.getAttribute('data-i18n');
        el.textContent = t(key, lang);
    });

    // Update all elements with data-i18n-placeholder attribute
    document.querySelectorAll('[data-i18n-placeholder]').forEach(el => {
        const key = el.getAttribute('data-i18n-placeholder');
        el.placeholder = t(key, lang);
    });

    // Update all elements with data-i18n-title attribute
    document.querySelectorAll('[data-i18n-title]').forEach(el => {
        const key = el.getAttribute('data-i18n-title');
        el.title = t(key, lang);
    });
    document.querySelectorAll('[data-i18n-aria-label]').forEach(el=>el.setAttribute('aria-label',t(el.dataset.i18nAriaLabel,lang)));

    // Update document language
    document.documentElement.lang = lang;
    document.documentElement.dir=languages.find(item=>item.code===lang)?.dir??'ltr';
}

export { t };

export function applyWorkspaceTranslations(language){
    applyTranslations(language);
    const groups={connection:'Model connection',recovery:'Workspace & recovery',appearance:'Appearance',advanced:'Advanced',plugins:'Plugins'};
    document.querySelectorAll('[data-settings-tab]').forEach(element=>element.textContent=t(groups[element.dataset.settingsTab]??element.dataset.settingsTab,language));
}

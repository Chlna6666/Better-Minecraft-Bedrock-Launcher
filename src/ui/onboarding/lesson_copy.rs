use crate::i18n::Locale;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Topic {
    Account,
    Game,
    Library,
    Mods,
    LeviLamina,
    Tools,
    Appearance,
    InstallDirectory,
}

type Lesson = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

impl Topic {
    pub(super) const ALL: [Self; 6] = [
        Self::Account,
        Self::Game,
        Self::Library,
        Self::Mods,
        Self::LeviLamina,
        Self::Tools,
    ];

    pub(super) fn title(self, locale: Locale) -> &'static str {
        self.lesson(locale).0
    }

    pub(super) fn subtitle(self, locale: Locale) -> &'static str {
        self.lesson(locale).1
    }

    pub(super) fn steps(self, locale: Locale) -> &'static [(&'static str, &'static str)] {
        self.lesson(locale).2
    }

    fn lesson(self, locale: Locale) -> Lesson {
        if self == Self::InstallDirectory {
            return match locale {
                Locale::ZhCn => (
                    "游戏安装在哪里？",
                    "实例是可单独启动的游戏版本。安装多个版本会占用更多空间，安装位置不必和启动器放在一起。",
                    &[
                        (
                            "选择有足够空间的位置",
                            "如果 C 盘空间紧张，可以在 D 盘或其他位置新建一个专用文件夹。也可以直接使用默认位置。",
                        ),
                        (
                            "添加实例安装目录",
                            "在「设置 → 游戏 → 目录」找到「实例安装目录」，点「添加目录」。选择刚建好的文件夹或填入完整路径，再点「保存」。",
                        ),
                        (
                            "决定是否设为默认",
                            "保存只登记路径，不会创建文件夹或搬移现有实例。可点「设为默认」，也可在每次安装时选择。",
                        ),
                    ],
                ),
                Locale::ZhTw => (
                    "遊戲要安裝在哪裡？",
                    "實例是可以獨立啟動的遊戲版本。安裝多個版本需要更多空間，安裝位置不必與啟動器相同。",
                    &[
                        (
                            "選擇空間充足的位置",
                            "如果 C 槽的空間不足，可在 D 槽或其他位置建立專用資料夾。也可以直接使用預設位置。",
                        ),
                        (
                            "新增實例安裝目錄",
                            "在「設定 → 遊戲 → 目錄」找到實例安裝目錄，按下新增目錄。選擇剛建立的資料夾或輸入完整路徑，再按「儲存」。",
                        ),
                        (
                            "選擇是否設為預設",
                            "儲存只會登記路徑，不會建立資料夾或移動現有實例。可以設為預設，也可在每次安裝時選擇。",
                        ),
                    ],
                ),
                Locale::EnUs => (
                    "Where should games go?",
                    "Each instance is a separate game installation. Extra versions take up space, but they don’t have to live beside the launcher.",
                    &[
                        (
                            "Find room for games",
                            "If C: is low on space, create a folder on D: or another drive. You can also keep the current location.",
                        ),
                        (
                            "Add the folder",
                            "In Settings → Game → Directories, select Add folder next to Instance installation folders. Choose the folder or enter its full path, then select Save.",
                        ),
                        (
                            "Choose a default if you like",
                            "Saving only registers the path. It won’t create a folder or move existing games. Select Set as default or choose a folder each time you install.",
                        ),
                    ],
                ),
                Locale::JaJp => (
                    "ゲームのインストール先",
                    "インスタンスは個別に起動できるゲームです。複数のバージョンには空き容量が必要ですが、ランチャーとは別の場所に保存できます。",
                    &[
                        (
                            "空き容量のある場所を選ぶ",
                            "C ドライブの空きが少なければ、D ドライブなどに専用フォルダーを作成しましょう。既定の場所でも構いません。",
                        ),
                        (
                            "フォルダーを追加する",
                            "「設定 → ゲーム → フォルダー」でインスタンスのインストール先を追加します。作成したフォルダーを選ぶかフルパスを入力し、「保存」を押します。",
                        ),
                        (
                            "必要に応じて既定にする",
                            "保存で登録されるのはパスだけです。フォルダーの作成や既存のゲームの移動は行いません。既定に設定するか、インストールのたびに選べます。",
                        ),
                    ],
                ),
                Locale::KoKr => (
                    "게임을 어디에 설치할까요?",
                    "인스턴스는 개별적으로 실행하는 게임입니다. 여러 버전을 설치하면 공간이 더 필요하지만, 런처와 같은 위치에 둘 필요는 없습니다.",
                    &[
                        (
                            "여유 공간이 있는 위치 고르기",
                            "C 드라이브가 부족하면 D 드라이브나 다른 곳에 전용 폴더를 만드세요. 기존 위치를 그대로 사용해도 됩니다.",
                        ),
                        (
                            "설치 폴더 추가하기",
                            "설정 → 게임 → 폴더에서 인스턴스 설치 폴더를 추가하세요. 만든 폴더를 선택하거나 전체 경로를 입력한 뒤 저장하세요.",
                        ),
                        (
                            "필요하면 기본값으로 지정하기",
                            "저장하면 경로만 등록합니다. 폴더를 만들거나 기존 게임을 이동하지 않습니다. 기본값으로 지정하거나 설치할 때마다 폴더를 선택하세요.",
                        ),
                    ],
                ),
            };
        }
        if self == Self::Appearance {
            return match locale {
                Locale::ZhCn => (
                    "选择主题色",
                    "使用正式设置中的色板。",
                    &[(
                        "主题色",
                        "点击色板中的颜色，或用「自定义」选色。选好后可以回到引导目录。",
                    )],
                ),
                Locale::ZhTw => (
                    "選擇主題色",
                    "使用正式設定中的色板。",
                    &[(
                        "主題色",
                        "點選色板中的顏色，或用「自訂」選色。選好後可以回到引導目錄。",
                    )],
                ),
                Locale::EnUs => (
                    "Choose an accent color",
                    "Use the same palette as Settings.",
                    &[(
                        "Accent color",
                        "Pick a swatch or use the custom color picker. Return to the guide when you’re ready.",
                    )],
                ),
                Locale::JaJp => (
                    "テーマカラーを選択",
                    "設定の色パレットを使用します。",
                    &[(
                        "テーマカラー",
                        "色見本を選ぶか、カスタム色を設定してからガイドに戻れます。",
                    )],
                ),
                Locale::KoKr => (
                    "테마 색상 선택",
                    "설정의 색상 팔레트를 사용합니다.",
                    &[(
                        "테마 색상",
                        "팔레트에서 고르거나 사용자 지정 색상을 선택한 후 안내로 돌아올 수 있습니다.",
                    )],
                ),
            };
        }
        let lessons = match locale {
            Locale::ZhCn => ZH_CN,
            Locale::ZhTw => ZH_TW,
            Locale::EnUs => EN_US,
            Locale::JaJp => JA_JP,
            Locale::KoKr => KO_KR,
        };
        lessons[self as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum AccountSection {
    #[default]
    Switch,
    Compatibility,
    Privacy,
}

impl AccountSection {
    pub(super) fn steps(self, locale: Locale) -> &'static [(&'static str, &'static str)] {
        match (self, locale) {
            (Self::Switch, _) => Topic::Account.steps(locale),
            (Self::Compatibility, Locale::ZhCn) => &[
                (
                    "Windows · GDK",
                    "BMCBL 将清单版本从 1.21.12000.20 起的包识别为 GDK。启动时会尝试传入所选账号的有效会话，登录结果以游戏内为准。",
                ),
                (
                    "Windows · UWP 与系统账号",
                    "UWP 各版本都不接收启动器指定的账号，请通过游戏或系统 Xbox 登录。GDK 选择系统 Xbox 账号时，也走微软官方登录。",
                ),
                (
                    "Linux · WineGDK",
                    "只有 UMU 运行器会尝试通过 WineGDK 传入所选账号的有效会话，其他运行器不会传入。",
                ),
            ],
            (Self::Privacy, Locale::ZhCn) => &[
                (
                    "密码只交给微软",
                    "BMCBL 通过设备代码获得授权，不接收微软密码。账号列表和各自的刷新令牌保存在 Windows 凭据管理器或 Linux 系统密钥环。",
                ),
                (
                    "启动时如何使用",
                    "Windows GDK 用一次性通道传递会话。Linux WineGDK 会临时把刷新令牌以明文写入 Wine 注册表，退出时尝试清理。请勿分享兼容环境目录。",
                ),
                (
                    "退出登录的范围",
                    "确认「退出登录」会移除 BMCBL 保存的该账号和刷新令牌，不会退出系统 Xbox 或其他设备。头像、玩家名和编号等缓存可能保留。",
                ),
            ],
            (Self::Compatibility, Locale::ZhTw) => &[
                (
                    "Windows · GDK",
                    "BMCBL 將資訊清單版本從 1.21.12000.20 起的套件識別為 GDK。啟動時會嘗試傳入所選帳號的有效工作階段，請以遊戲內的登入結果為準。",
                ),
                (
                    "Windows · UWP 與系統帳號",
                    "各版本 UWP 都不接受啟動器指定的帳號，請透過遊戲或系統 Xbox 登入。GDK 選擇系統 Xbox 帳號時，也使用微軟官方登入。",
                ),
                (
                    "Linux · WineGDK",
                    "只有 UMU 執行器會嘗試透過 WineGDK 傳入所選帳號的有效工作階段，其他執行器不會傳入。",
                ),
            ],
            (Self::Privacy, Locale::ZhTw) => &[
                (
                    "密碼只交給微軟",
                    "BMCBL 透過裝置代碼取得授權，不會收到微軟密碼。帳號清單與個別重新整理權杖由 Windows 認證管理員或 Linux 系統金鑰圈保管。",
                ),
                (
                    "啟動時如何使用",
                    "Windows GDK 使用一次性通道傳送工作階段。Linux WineGDK 會暫時以明文將重新整理權杖寫進 Wine 登錄檔，結束時嘗試清除。請勿分享相容環境資料夾。",
                ),
                (
                    "登出的範圍",
                    "確認登出會移除 BMCBL 儲存的該帳號與重新整理權杖，不會登出系統 Xbox 或其他裝置。頭像、玩家名稱及編號等快取仍可能保留。",
                ),
            ],
            (Self::Compatibility, Locale::EnUs) => &[
                (
                    "Windows · GDK",
                    "BMCBL treats package manifest version 1.21.12000.20 and later as GDK. It tries to pass the selected account’s valid session at launch. Check the name in-game.",
                ),
                (
                    "Windows · UWP and system accounts",
                    "No UWP version accepts BMCBL’s account selection. Sign in through the game or Xbox on Windows. GDK also uses Microsoft’s sign-in when you choose the system Xbox account.",
                ),
                (
                    "Linux · WineGDK",
                    "Only the UMU runner tries to pass the selected session through WineGDK. Other runners don’t pass your account.",
                ),
            ],
            (Self::Privacy, Locale::EnUs) => &[
                (
                    "Your password stays with Microsoft",
                    "BMCBL uses a device code, not your password. Windows Credential Manager or the Linux system keyring stores the account list and each account’s refresh token.",
                ),
                (
                    "At launch",
                    "Windows GDK uses a one-time channel. Linux WineGDK temporarily writes a plaintext refresh token to the Wine registry and tries to clear it on exit. Don’t share the Wine prefix.",
                ),
                (
                    "Signing out",
                    "Signing out removes that account and refresh token from BMCBL, not from Xbox on Windows or other devices. Cached names, player IDs and avatars may remain.",
                ),
            ],
            (Self::Compatibility, Locale::JaJp) => &[
                (
                    "Windows · GDK",
                    "BMCBL はパッケージのマニフェストが 1.21.12000.20 以降なら GDK と判定します。起動時に選択中の有効なセッションを渡します。ログイン結果はゲーム内で確認してください。",
                ),
                (
                    "Windows · UWP とシステムアカウント",
                    "どの UWP 版でも BMCBL からアカウントを指定できません。ゲームまたは Windows の Xbox でログインしてください。GDK でもシステムの Xbox を選ぶと Microsoft の標準ログインになります。",
                ),
                (
                    "Linux · WineGDK",
                    "選択中のセッションを WineGDK に渡そうとするのは UMU ランナーのみです。他のランナーには渡しません。",
                ),
            ],
            (Self::Privacy, Locale::JaJp) => &[
                (
                    "パスワードは Microsoft のみに入力",
                    "BMCBL はデバイスコードで認証し、パスワードを受け取りません。アカウント一覧と個別の更新トークンは Windows 資格情報マネージャーまたは Linux のキーリングに保存されます。",
                ),
                (
                    "起動時の扱い",
                    "Windows GDK は一度限りの経路でセッションを渡します。Linux WineGDK は一時的に平文の更新トークンを Wine レジストリに書き込み、終了時に削除を試みます。Wine の環境フォルダーは共有しないでください。",
                ),
                (
                    "ログアウトの範囲",
                    "BMCBL の該当アカウントと更新トークンを削除します。Windows の Xbox や他の端末はログアウトしません。名前や ID、画像のキャッシュが残る場合があります。",
                ),
            ],
            (Self::Compatibility, Locale::KoKr) => &[
                (
                    "Windows · GDK",
                    "BMCBL은 패키지 매니페스트 버전 1.21.12000.20부터 GDK로 분류합니다. 실행 시 선택한 계정의 유효한 세션 전달을 시도합니다. 게임에서 로그인 결과를 확인하세요.",
                ),
                (
                    "Windows · UWP 및 시스템 계정",
                    "모든 UWP 버전에서 BMCBL의 계정 선택은 적용되지 않습니다. 게임 또는 Windows의 Xbox에서 로그인하세요. GDK에서 시스템 Xbox 계정을 선택해도 Microsoft의 기본 로그인을 사용합니다.",
                ),
                (
                    "Linux · WineGDK",
                    "UMU 실행기만 WineGDK를 통해 선택한 계정의 세션 전달을 시도하며 다른 실행기는 계정을 전달하지 않습니다.",
                ),
            ],
            (Self::Privacy, Locale::KoKr) => &[
                (
                    "암호는 Microsoft에만 입력",
                    "BMCBL은 장치 코드로 인증하므로 암호를 받지 않습니다. Windows 자격 증명 관리자 또는 Linux 시스템 키링에 계정 목록과 각 계정의 새로 고침 토큰을 저장합니다.",
                ),
                (
                    "실행 시 처리",
                    "Windows GDK는 일회용 통로로 세션을 전달합니다. Linux WineGDK는 Wine 레지스트리에 새로 고침 토큰을 일시적으로 평문 저장하고 종료 시 삭제를 시도합니다. Wine 환경 폴더는 공유하지 마세요.",
                ),
                (
                    "로그아웃 범위",
                    "BMCBL에서 저장한 해당 계정과 새로 고침 토큰을 삭제합니다. Windows Xbox나 다른 기기에서는 로그아웃되지 않습니다. 이름과 ID, 프로필 사진 캐시가 남을 수 있습니다.",
                ),
            ],
        }
    }
}

const ZH_CN: [Lesson; 6] = [
    (
        "多账号登录与切换",
        "分别保存登录凭据，启动前选择账号。",
        &[
            (
                "添加 Microsoft 账号",
                "点右上角头像，再点「添加账号」。只在微软官方页面输入设备代码并确认，不要把代码发给别人。每个账号分别添加。",
            ),
            (
                "启动前切换",
                "在要用的账号旁点「切换」，等它显示「当前账号」再启动。切换不会改变已运行游戏的登录状态。",
            ),
            (
                "存档目录不是登录账号",
                "游戏库里的玩家目录只决定查看和管理谁的数据。选目录不会登录，切换账号也不会搬移世界。",
            ),
        ],
    ),
    (
        "安装并启动基岩版",
        "第一次玩可直接在线安装原版，不用准备安装包。",
        &[
            (
                "选一个正式版",
                "在「探索 → 游戏版本」选正式版，点「安装」。GDK 和 UWP 是 Windows 基岩版的两种发行方式，都不是 Java 版。",
            ),
            (
                "创建游戏实例",
                "实例就是一份可单独启动的游戏。给它起名，「加载器」保留「原版」，点「开始安装」。已有安装包可用「本地安装」。",
            ),
            (
                "进入游戏",
                "安装完成后回到「游玩」，选刚才的实例，点「启动游戏」。只玩原版，到这里就可以了。",
            ),
        ],
    ),
    (
        "管理实例与游戏数据",
        "安装目录放游戏程序，游戏数据位置存放世界和资源。",
        &[
            (
                "先选实例",
                "在「游戏库 → 实例」选中游戏。Windows GDK 可在安装时或「实例设置」中选择「游戏数据位置」，保存后下次启动生效。",
            ),
            (
                "GDK：共享还是隔离？",
                "「游戏默认」与同渠道版本共享；「实例内隔离」存到各自实例里。自定义可选其他盘，选同一文件夹就会共享。换位置不搬存档，先备份；找不到世界先核对原位置和玩家目录。",
            ),
            (
                "UWP：先看数据保护提示",
                "UWP 通常使用系统包的 LocalState，界面没有上述三项。启动时如需切换商店版注册，按提示让 BMCBL 备份并校验。恢复时不会覆盖非空目录。",
            ),
        ],
    ),
    (
        "附加包还是模组？",
        "附加包由游戏直接读取，模组需要加载器来运行。",
        &[
            (
                "资源包和行为包",
                "换材质或给世界添加生物等玩法，可用 .mcpack 或 .mcaddon。在「游戏库 → 资源包 → 导入」选文件，再到游戏里的世界设置中启用。",
            ),
            (
                "模组为什么需要加载器？",
                "模组会运行额外的程序。加载器负责在游戏启动时把它们载入。去「探索 → 模组」，按作者要求选「LeviLamina」或「原生模组」，两者不能互换。",
            ),
            (
                "安装原生模组",
                "原生模组使用 BMCBL 自带的 BLoader。只选可信来源，按作者说明核对游戏版本，再选文件和目标实例。Windows 上低于 1.21 的 UWP 不支持 BLoader。",
            ),
        ],
    ),
    (
        "安装 LeviLamina 模组",
        "游戏、LeviLamina 和模组三者的版本要匹配。",
        &[
            (
                "先选模组，再看可用实例",
                "打开「探索 → 模组 → LeviLamina」，查看项目的「全部版本」和「依赖」，点「选择安装实例」。有匹配项就选实例和模组版本，确认安装。",
            ),
            (
                "没有匹配的实例？",
                "「创建并安装」会尝试一起安装兼容的游戏、加载器和模组。想用已有的 GDK 实例？在「游戏库 → 实例设置 → 安装加载器」选择所需版本，再回到模组项目安装。",
            ),
            (
                "确认模组已启用",
                "在「游戏库 → 模组」检查开关，再启动同一实例。以后新装支持 LeviLamina 的 GDK 正式版时，也可以在安装窗口的「加载器」中直接选版本。",
            ),
        ],
    ),
    (
        "遇到问题时",
        "按症状查原因。游戏正常时可以跳过。",
        &[
            (
                "游戏打不开",
                "打开「工具箱 → 诊断中心」，检查网络和启动所需的组件。先看哪一项没有通过。",
            ),
            (
                "下载或安装失败",
                "点顶部的下载图标查看失败任务。先读失败原因，再决定是否重试。",
            ),
            (
                "装了模组后闪退",
                "在「游戏库 → 模组」停用刚装的模组，再启动同一实例。如果恢复正常，核对游戏、加载器和模组版本，以及是否缺少依赖。",
            ),
        ],
    ),
];

const ZH_TW: [Lesson; 6] = [
    (
        "多帳號登入與切換",
        "分別儲存登入憑證，啟動前選擇帳號。",
        &[
            (
                "新增 Microsoft 帳號",
                "點選右上角頭像，再按「新增帳號」。只在微軟官方頁面輸入裝置代碼並確認，請勿分享代碼。每個帳號分別新增。",
            ),
            (
                "啟動前切換",
                "在想使用的帳號旁按「切換」，等它顯示為目前帳號後再啟動。切換不會變更執行中遊戲的登入狀態。",
            ),
            (
                "存檔目錄不是登入帳號",
                "遊戲庫的玩家目錄只決定要管理誰的資料。選擇目錄不會登入，切換帳號也不會移動世界。",
            ),
        ],
    ),
    (
        "安裝並啟動基岩版",
        "第一次玩可直接線上安裝原版，不必準備安裝套件。",
        &[
            (
                "選擇正式版",
                "前往「探索 → 遊戲版本」，選擇正式版並按「安裝」。GDK 與 UWP 是 Windows 基岩版的兩種發行方式，都不是 Java 版。",
            ),
            (
                "建立遊戲執行個體",
                "執行個體是一份可獨立啟動的遊戲。命名後，將「載入器」保留為「原版」，按「開始安裝」。已有安裝套件可用「本機安裝」。",
            ),
            (
                "進入遊戲",
                "安裝完成後回到「遊玩」，選擇剛建立的執行個體，按「啟動遊戲」。只玩原版就不必再設定。",
            ),
        ],
    ),
    (
        "管理實例與遊戲資料",
        "安裝目錄存放遊戲程式，遊戲資料位置存放世界和資源。",
        &[
            (
                "先選擇實例",
                "在「遊戲庫 → 實例」選擇遊戲。Windows GDK 可在安裝時或「實例設定」中選擇遊戲資料位置，儲存後下次啟動生效。",
            ),
            (
                "GDK：共用或隔離？",
                "遊戲預設位置由同一發行通道的版本共用；隔離時則存放在各自的實例內。也可選其他磁碟機，指定同一資料夾就會共用。變更位置不會搬移存檔，請先備份。找不到世界時請核對原位置與玩家目錄。",
            ),
            (
                "UWP：先看資料保護提示",
                "UWP 通常使用系統套件的 LocalState，介面不提供上述三項。啟動時若要切換商店版註冊，依提示讓 BMCBL 備份並驗證。還原時不會覆寫非空目錄。",
            ),
        ],
    ),
    (
        "附加套件還是模組？",
        "遊戲可直接讀取附加套件，模組則需要載入器。",
        &[
            (
                "資源包與行為包",
                "想換材質或在世界中新增生物，可使用 .mcpack 或 .mcaddon。在「遊戲庫 → 資源包 → 匯入」選擇檔案，再到遊戲的世界設定中啟用。",
            ),
            (
                "為什麼模組需要載入器？",
                "模組會執行額外的程式，由載入器在遊戲啟動時載入。在「探索 → 模組」依作者說明選擇「LeviLamina」或「原生模組」，兩者不能互換。",
            ),
            (
                "安裝原生模組",
                "原生模組使用 BMCBL 內建的 BLoader。請只選可信來源，依作者說明核對遊戲版本，再選檔案和目標執行個體。Windows 上低於 1.21 的 UWP 不支援 BLoader。",
            ),
        ],
    ),
    (
        "安裝 LeviLamina 模組",
        "遊戲、LeviLamina 與模組的版本必須相容。",
        &[
            (
                "先選模組，再看可用的執行個體",
                "前往「探索 → 模組 → LeviLamina」，查看專案的「全部版本」與「依賴」，按「選擇安裝執行個體」。如有相容項目，選擇執行個體和模組版本並確認安裝。",
            ),
            (
                "沒有相容的執行個體？",
                "「建立並安裝」會嘗試一併安裝相容的遊戲、載入器和模組。若要使用現有的 GDK 執行個體，在「遊戲庫 → 執行個體設定 → 安裝載入器」選擇所需版本，再回到專案安裝模組。",
            ),
            (
                "確認模組已啟用",
                "在「遊戲庫 → 模組」檢查開關，再啟動同一個執行個體。日後新安裝支援 LeviLamina 的 GDK 正式版時，也可直接在安裝視窗的「載入器」中選擇版本。",
            ),
        ],
    ),
    (
        "遇到問題時",
        "依照症狀找原因。遊戲正常時可以略過。",
        &[
            (
                "遊戲無法啟動",
                "開啟「工具箱 → 診斷中心」，檢查網路與啟動所需的元件，先看哪一項未通過。",
            ),
            (
                "下載或安裝失敗",
                "點選頂端的下載圖示，開啟失敗的工作。先查看失敗原因，再決定是否重試。",
            ),
            (
                "安裝模組後閃退",
                "在「遊戲庫 → 模組」停用剛安裝的模組，重新啟動相同的執行個體。若恢復正常，請核對遊戲、載入器與模組版本以及相依項目。",
            ),
        ],
    ),
];

const EN_US: [Lesson; 6] = [
    (
        "Multiple accounts",
        "Save separate sign-ins and switch before launching.",
        &[
            (
                "Add a Microsoft account",
                "Select your avatar at the top right, then Add account. Enter the device code only on Microsoft’s site. Never share it. Repeat for each account.",
            ),
            (
                "Switch before you launch",
                "Select Switch next to an account and wait for Current account before launching. Switching won’t change who’s signed in to a running game.",
            ),
            (
                "Player folders are separate",
                "A player folder in Game Library selects the data you manage, not who signs in. Switching accounts doesn’t move worlds.",
            ),
        ],
    ),
    (
        "Install and play Bedrock",
        "Start with vanilla Bedrock. You can download it directly.",
        &[
            (
                "Choose a release",
                "Open Explore → Game versions and select Install next to a release. GDK and UWP are Windows editions of Bedrock, not Java Edition.",
            ),
            (
                "Create an instance",
                "An instance is a separate copy of the game. Name it, leave Loader set to Vanilla and select Install. Already have a package? Use Install (Local).",
            ),
            (
                "Start playing",
                "After installation, go to Play, select your new instance and choose Launch game. That’s all you need for vanilla play.",
            ),
        ],
    ),
    (
        "Instances and game data",
        "The install folder holds the game. The data folder holds worlds and resources.",
        &[
            (
                "Choose an instance",
                "Open Game Library → Instances. On Windows GDK, choose Game data location during installation or in Instance Settings. Changes apply at the next launch.",
            ),
            (
                "GDK: shared or isolated?",
                "Game default shares data within a channel. Isolated keeps it in each instance. Pick another drive with Custom; the same folder means shared data. Back up first. Changing folders doesn’t move worlds. Check the old location and player folder if a world is missing.",
            ),
            (
                "UWP: check the backup prompt",
                "UWP normally uses the package’s LocalState, without those three choices. If launching requires changing the Store registration, follow the prompt to back up and verify data. Restore won’t overwrite a nonempty folder.",
            ),
        ],
    ),
    (
        "Add-on or mod?",
        "Bedrock reads add-ons directly. Mods need a loader.",
        &[
            (
                "Resource and behavior packs",
                "To change textures or add creatures, go to Library → Packs → Import and select a .mcpack or .mcaddon file. Activate the pack in your world settings in Minecraft.",
            ),
            (
                "What does a loader do?",
                "Mods run extra code. A loader starts that code with the game. Under Explore → Mods, choose LeviLamina or Native mods as specified by the author. They aren’t interchangeable.",
            ),
            (
                "Install a native mod",
                "BMCBL includes BLoader for native mods. Use trusted files, check the author’s supported game versions, then choose a file and instance. On Windows, UWP versions before 1.21 don’t support BLoader.",
            ),
        ],
    ),
    (
        "Install a LeviLamina mod",
        "The game, LeviLamina and the mod need compatible versions.",
        &[
            (
                "Start with a mod",
                "Open Explore → Mods → LeviLamina. Check All Versions and Dependencies, then choose Select installation target. If a match appears, select the instance and mod version, then install.",
            ),
            (
                "No matching instance?",
                "Create and install looks for a compatible game, loader and mod to install together. To keep an existing GDK instance, choose the required version in Library → Instance settings → Install loader, then return to install the mod.",
            ),
            (
                "Check that the mod is on",
                "Check the switch in Library → Mods, then launch that instance. Next time you install a supported GDK release, you can pick a LeviLamina version in the Loader menu during setup.",
            ),
        ],
    ),
    (
        "Troubleshooting",
        "Only use this if something goes wrong.",
        &[
            (
                "The game won’t start",
                "Open Toolbox → Diagnostics to check your network and the components needed to start the game. Look for the first failed check.",
            ),
            (
                "A download or installation failed",
                "Select the download icon at the top and open the failed task. Read the error before retrying.",
            ),
            (
                "The game crashes after adding a mod",
                "In Library → Mods, disable the new mod and relaunch the same instance. If it works, check the game, loader and mod versions, then look for missing dependencies.",
            ),
        ],
    ),
];

const JA_JP: [Lesson; 6] = [
    (
        "複数のアカウント",
        "アカウントごとにログイン情報を保存し、起動前に切り替えます。",
        &[
            (
                "Microsoft アカウントを追加",
                "右上のアバターからアカウントを追加します。デバイスコードは Microsoft 公式ページでのみ入力し、他人には教えないでください。アカウントごとに繰り返します。",
            ),
            (
                "起動前に切り替える",
                "対象のアカウントに切り替え、現在のアカウントとして表示されてから起動します。起動中のゲームのログイン状態は変わりません。",
            ),
            (
                "プレイヤーフォルダーとの違い",
                "ライブラリのプレイヤーフォルダーは管理対象のデータを選ぶだけです。ログインには使われず、切り替えてもワールドは移動しません。",
            ),
        ],
    ),
    (
        "統合版をインストールして遊ぶ",
        "初めてならバニラで始めましょう。インストール用のファイルは不要です。",
        &[
            (
                "正式版を選ぶ",
                "「探索 → ゲーム」で正式版の「インストール」を選びます。GDK と UWP は Windows 向け統合版の配布形式で、Java 版ではありません。",
            ),
            (
                "インスタンスを作成する",
                "インスタンスとは、個別に起動できるゲームのことです。名前を付け、「ローダー」は「バニラ」のまま「インストール開始」を押します。手元にパッケージがあれば「ローカルからインストール」も使えます。",
            ),
            (
                "ゲームを起動する",
                "インストール後に「プレイ」へ戻り、作成したインスタンスを選んで起動します。バニラで遊ぶなら、これで準備完了です。",
            ),
        ],
    ),
    (
        "インスタンスとゲームデータ",
        "ゲーム本体のインストール先と、ワールドやリソースの保存先は別の設定です。",
        &[
            (
                "インスタンスを選ぶ",
                "ゲームライブラリからインスタンスを選びます。Windows GDK ではインストール時またはインスタンス設定でデータの保存先を指定でき、次回起動時に反映されます。",
            ),
            (
                "GDK：共有と分離",
                "既定では同じ配信チャネルで共有し、分離すると各インスタンス内に保存します。別ドライブも指定できますが、同じフォルダーは共有されます。変更してもワールドは移動しません。先にバックアップし、見つからない場合は元の場所とプレイヤーフォルダーを確認してください。",
            ),
            (
                "UWP：データ保護の確認",
                "UWP は通常パッケージの LocalState を使用し、上の 3 つは選択できません。起動時にストア版の登録の切り替えが必要なら、案内に沿ってバックアップと検証を行います。空でないフォルダーには復元しません。",
            ),
        ],
    ),
    (
        "アドオンと MOD の違い",
        "アドオンはゲームが直接読み込みます。MOD にはローダーが必要です。",
        &[
            (
                "リソースパックとビヘイビアーパック",
                "見た目を変えたり生き物を追加したりするには、「ライブラリ → リソース → インポート」で .mcpack や .mcaddon を選び、ゲームのワールド設定で有効にします。",
            ),
            (
                "ローダーとは？",
                "MOD のプログラムをゲームの起動時に読み込む仕組みです。「探索 → モッド」で作者の指定に合わせて「LeviLamina」か「ネイティブ Mod」を選びます。両者に互換性はありません。",
            ),
            (
                "ネイティブ MOD を入れる",
                "BMCBL 内蔵の BLoader を使います。信頼できる配布元で対応ゲームバージョンを確認し、ファイルとインスタンスを選びます。Windows の 1.21 未満の UWP 版では BLoader は使えません。",
            ),
        ],
    ),
    (
        "LeviLamina の MOD を入れる",
        "ゲーム、LeviLamina、MOD の各バージョンを合わせます。",
        &[
            (
                "使いたい MOD を探す",
                "「探索 → モッド → LeviLamina」で「全バージョン」と「依存関係」を確認し、「インストール先を選択」を押します。候補があれば、インスタンスと MOD のバージョンを選んでインストールします。",
            ),
            (
                "対応するインスタンスがない場合",
                "「作成してインストール」で対応するゲーム、ローダー、MOD をまとめて探して導入できます。既存の GDK 版を使う場合は、ライブラリのインスタンス設定で「ローダーをインストール」から必要なバージョンを選び、MOD のページに戻ってインストールします。",
            ),
            (
                "有効になっているか確認する",
                "「ライブラリ → モッド」でスイッチを確認し、そのインスタンスを起動します。対応する GDK 正式版を新しくインストールする際にも「ローダー」で LeviLamina のバージョンを選べます。",
            ),
        ],
    ),
    (
        "困ったときは",
        "問題がなければ読み飛ばせます。",
        &[
            (
                "ゲームが起動しない",
                "「ツールボックス → 診断センター」でネットワークや起動に必要な項目を確認し、失敗したチェックを調べます。",
            ),
            (
                "ダウンロードやインストールに失敗した",
                "上部のダウンロードアイコンから失敗したタスクを開き、エラーの内容を確認してから再試行します。",
            ),
            (
                "MOD の追加後にゲームが落ちる",
                "「ライブラリ → モッド」で追加した MOD を無効にし、同じインスタンスを起動します。改善したら、ゲーム、ローダー、MOD のバージョンと依存関係を確認しましょう。",
            ),
        ],
    ),
];

const KO_KR: [Lesson; 6] = [
    (
        "여러 계정 사용",
        "계정별 로그인 정보를 저장하고 실행 전에 전환합니다.",
        &[
            (
                "Microsoft 계정 추가",
                "오른쪽 위 프로필 사진에서 계정 추가를 선택하세요. 장치 코드는 Microsoft 공식 페이지에서만 입력하고 누구에게도 공유하지 마세요. 계정별로 반복하세요.",
            ),
            (
                "실행 전에 전환",
                "원하는 계정 옆에서 전환을 누르고 현재 계정으로 표시되면 실행하세요. 이미 실행 중인 게임의 로그인 상태는 바뀌지 않습니다.",
            ),
            (
                "플레이어 폴더와의 차이",
                "게임 라이브러리의 플레이어 폴더는 관리할 데이터를 고를 뿐 로그인에 쓰이지 않습니다. 계정을 바꿔도 월드는 이동하지 않습니다.",
            ),
        ],
    ),
    (
        "베드락 설치 및 실행",
        "처음에는 바닐라로 시작하세요. 설치 파일은 따로 준비하지 않아도 됩니다.",
        &[
            (
                "정식 버전 선택",
                "탐색 → 게임 버전에서 정식 버전 옆의 설치를 누르세요. GDK와 UWP는 Windows용 베드락의 배포 방식이며 Java 에디션이 아닙니다.",
            ),
            (
                "인스턴스 만들기",
                "인스턴스는 따로 실행할 수 있는 게임 사본입니다. 이름을 정하고 로더를 바닐라로 둔 채 설치 시작을 누르세요. 이미 설치 파일이 있으면 로컬 설치를 이용하세요.",
            ),
            (
                "게임 시작",
                "설치가 끝나면 플레이로 돌아가 방금 만든 인스턴스를 선택하고 게임을 실행하세요. 바닐라로 즐기려면 여기까지면 충분합니다.",
            ),
        ],
    ),
    (
        "인스턴스와 게임 데이터",
        "설치 폴더에는 게임이, 데이터 폴더에는 월드와 리소스가 저장됩니다.",
        &[
            (
                "인스턴스 선택",
                "게임 라이브러리에서 인스턴스를 선택하세요. Windows GDK는 설치할 때나 인스턴스 설정에서 게임 데이터 위치를 선택합니다. 저장하면 다음 실행부터 적용됩니다.",
            ),
            (
                "GDK: 공유 또는 격리",
                "게임 기본 위치는 같은 배포 채널끼리 공유하며, 격리하면 각 인스턴스에 저장합니다. 다른 드라이브도 선택할 수 있지만 같은 폴더는 공유됩니다. 위치를 바꿔도 월드는 이동하지 않으니 먼저 백업하세요. 월드가 안 보이면 원래 위치와 플레이어 폴더를 확인하세요.",
            ),
            (
                "UWP: 데이터 보호 안내 확인",
                "UWP는 보통 시스템 패키지의 LocalState를 사용하며 위 세 가지 선택지는 표시되지 않습니다. 실행 시 스토어 버전 등록을 바꿔야 한다면 안내에 따라 백업과 검증을 진행하세요. 비어 있지 않은 폴더에는 복원하지 않습니다.",
            ),
        ],
    ),
    (
        "애드온과 모드의 차이",
        "애드온은 게임이 직접 읽고 모드는 로더를 통해 실행합니다.",
        &[
            (
                "리소스 팩과 행동 팩",
                "텍스처를 바꾸거나 생물을 추가하려면 라이브러리 → 리소스 → 가져오기에서 .mcpack 또는 .mcaddon 파일을 선택하고 게임의 월드 설정에서 활성화하세요.",
            ),
            (
                "로더가 왜 필요한가요?",
                "모드는 추가 프로그램입니다. 로더가 게임 시작 시 이 프로그램을 불러옵니다. 탐색 → 모드에서 제작자의 안내에 따라 LeviLamina 또는 네이티브 모드를 선택하세요. 서로 대체할 수 없습니다.",
            ),
            (
                "네이티브 모드 설치",
                "BMCBL에 포함된 BLoader를 사용합니다. 신뢰할 수 있는 출처에서 지원하는 게임 버전을 확인한 뒤 파일과 대상 인스턴스를 고르세요. Windows의 1.21 미만 UWP 버전은 BLoader를 지원하지 않습니다.",
            ),
        ],
    ),
    (
        "LeviLamina 모드 설치",
        "게임, LeviLamina, 모드 버전이 서로 호환되어야 합니다.",
        &[
            (
                "원하는 모드 찾기",
                "탐색 → 모드 → LeviLamina에서 프로젝트의 전체 버전과 의존성을 확인하고 설치 대상 선택을 누르세요. 호환되는 인스턴스가 있으면 인스턴스와 모드 버전을 선택해 설치하세요.",
            ),
            (
                "호환되는 인스턴스가 없다면",
                "생성 및 설치를 누르면 호환되는 게임, 로더, 모드를 찾아 함께 설치합니다. 기존 GDK를 쓰려면 라이브러리의 인스턴스 설정에서 로더 설치를 눌러 필요한 버전을 선택한 뒤 모드 페이지로 돌아가 설치하세요.",
            ),
            (
                "모드 활성화 확인",
                "라이브러리 → 모드에서 스위치를 확인하고 해당 인스턴스를 실행하세요. 지원되는 GDK 정식 버전을 새로 설치할 때도 로더 메뉴에서 LeviLamina 버전을 고를 수 있습니다.",
            ),
        ],
    ),
    (
        "문제가 생겼을 때",
        "게임이 정상적으로 작동하면 건너뛰세요.",
        &[
            (
                "게임이 실행되지 않아요",
                "도구 상자 → 진단 센터에서 네트워크와 실행에 필요한 구성 요소를 검사하고 실패한 항목을 확인하세요.",
            ),
            (
                "다운로드나 설치에 실패했어요",
                "상단의 다운로드 아이콘을 누르고 실패한 작업을 여세요. 다시 시도하기 전에 오류 내용을 확인하세요.",
            ),
            (
                "모드를 추가한 뒤 게임이 종료돼요",
                "라이브러리 → 모드에서 새 모드를 끄고 같은 인스턴스를 다시 실행하세요. 정상 작동하면 게임, 로더, 모드 버전과 누락된 의존성이 있는지 확인하세요.",
            ),
        ],
    ),
];
